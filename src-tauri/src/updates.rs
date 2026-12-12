use crate::inventory::{Device, InventorySnapshot};
use serde::{Deserialize, Serialize};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{
    DECIMAL, DISP_E_MEMBERNOTFOUND, DISP_E_UNKNOWNNAME, E_NOINTERFACE, E_NOTIMPL, SYSTEMTIME,
    VARIANT_FALSE,
};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize,
};
use windows::Win32::System::UpdateAgent::*;
use windows::Win32::System::Variant::{VARIANT, VariantTimeToSystemTime};
use windows::core::{BSTR, Interface, Ref, implement};

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WindowsUpdateResult {
    pub candidates: Vec<DriverCandidate>,
    pub is_partial: bool,
    pub skipped_entries: usize,
    pub warnings: Vec<UpdateWarning>,
    /// A Windows policy that hides drivers from this search, if one is set.
    pub policy_note: Option<&'static str>,
}

#[derive(Serialize)]
pub struct UpdateWarning {
    pub code: String,
    description: &'static str,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DriverCandidate {
    pub source: DriverCandidateSource,
    pub key: Option<String>,
    pub update_id: Option<String>,
    pub packages: Vec<UpdatePackage>,
    pub title: String,
    pub provider: Option<String>,
    pub version: Option<String>,
    pub date: Option<String>,
    /// Display only: Windows Update's download size in bytes, unknown unless 1..=`MAX_UPDATE_SIZE`.
    pub size: Option<u64>,
    pub driver_class: Option<String>,
    pub is_optional: Option<bool>,
    pub auto_selection: Option<UpdateSelection>,
    pub security_severity: Option<&'static str>,
    pub matches: Vec<DriverCandidateMatch>,
}

/// The largest size shown for an update (and accepted from the display cache).
pub(crate) const MAX_UPDATE_SIZE: u64 = 4 * 1024 * 1024 * 1024;

#[derive(Serialize, Deserialize, Clone, Copy)]
#[serde(rename_all = "snake_case")]
pub enum UpdateSelection {
    WindowsPolicy,
    IfDownloaded,
    Never,
    Always,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdatePackage {
    pub name: String,
    pub package_key: String,
    #[serde(skip)]
    pub url: reqwest::Url,
}

impl UpdatePackage {
    fn new(name: String, url: reqwest::Url) -> Self {
        Self {
            name,
            package_key: crate::packages::package_resource_key(&url),
            url,
        }
    }
}

#[derive(Serialize)]
pub enum DriverCandidateSource {
    WindowsUpdate,
}

#[derive(Serialize, Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct DriverCandidateMatch {
    pub instance_id: String,
    pub device_name: String,
    pub hardware_identifier: String,
    pub kind: DriverCandidateMatchKind,
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum DriverCandidateMatchKind {
    HardwareId,
    CompatibleId,
}

const FIRMWARE_GUID: &str = "f2e7dd72-6468-4e36-b6f1-6488f42c1b52";
pub(crate) const SEARCH_TIMEOUT: Duration = Duration::from_secs(180);
const SEARCH_POLL: Duration = Duration::from_millis(150);
const CRITERIA: &str = "IsInstalled=0 and IsHidden=0 and Type='Driver'";
const CANCELLED: &str = "Проверка Windows Update отменена.";
static SEARCH_GATE: Mutex<()> = Mutex::new(());

pub fn search_cancellable(
    snapshot: &InventorySnapshot,
    cancelled: &AtomicBool,
) -> Result<WindowsUpdateResult, String> {
    let _search_gate = SEARCH_GATE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    check_cancelled(cancelled)?;
    unsafe {
        CoInitializeEx(None, COINIT_MULTITHREADED)
            .ok()
            .map_err(windows_error)?;
    }
    let _apartment = ComApartment;
    search_updates(snapshot, cancelled)
}

struct ComApartment;

impl Drop for ComApartment {
    fn drop(&mut self) {
        unsafe { CoUninitialize() };
    }
}

#[implement(ISearchCompletedCallback)]
struct Completion;

impl ISearchCompletedCallback_Impl for Completion_Impl {
    fn Invoke(
        &self,
        _: Ref<ISearchJob>,
        _: Ref<ISearchCompletedCallbackArgs>,
    ) -> windows::core::Result<()> {
        Ok(())
    }
}

fn search_updates(
    snapshot: &InventorySnapshot,
    cancelled: &AtomicBool,
) -> Result<WindowsUpdateResult, String> {
    let session: IUpdateSession =
        unsafe { CoCreateInstance(&UpdateSession, None, CLSCTX_INPROC_SERVER) }
            .map_err(windows_error)?;
    let callback: ISearchCompletedCallback = Completion.into();
    let (searcher, job) = unsafe {
        session
            .SetClientApplicationID(&BSTR::from("DriverUpdater"))
            .map_err(windows_error)?;
        let searcher = session.CreateUpdateSearcher().map_err(windows_error)?;
        searcher
            .SetCanAutomaticallyUpgradeService(VARIANT_FALSE)
            .map_err(windows_error)?;
        check_cancelled(cancelled)?;
        let job = searcher
            .BeginSearch(&BSTR::from(CRITERIA), &callback, &VARIANT::default())
            .map_err(windows_error)?;
        (searcher, job)
    };

    let search = (|| {
        let start = Instant::now();
        loop {
            check_cancelled(cancelled)?;
            if unsafe { job.IsCompleted() }
                .map_err(windows_error)?
                .as_bool()
            {
                break;
            }
            if start.elapsed() >= SEARCH_TIMEOUT {
                return Err("Истекло время ожидания Windows Update.".into());
            }
            std::thread::sleep(SEARCH_POLL);
        }
        let result = unsafe { searcher.EndSearch(&job) }.map_err(windows_error)?;
        read_result(&result, snapshot, cancelled)
    })();

    unsafe {
        if search.is_err() {
            let _ = job.RequestAbort();
        }
        let cleanup = job.CleanUp().map_err(windows_error);
        search.and_then(|result| cleanup.map(|()| result))
    }
}

fn check_cancelled(cancelled: &AtomicBool) -> Result<(), String> {
    if cancelled.load(Ordering::Relaxed) {
        return Err(CANCELLED.into());
    }
    Ok(())
}

fn read_result(
    result: &ISearchResult,
    snapshot: &InventorySnapshot,
    cancelled: &AtomicBool,
) -> Result<WindowsUpdateResult, String> {
    let status = unsafe { result.ResultCode() }.map_err(windows_error)?;
    let mut warnings = search_warnings(result);
    if status != orcSucceeded && status != orcSucceededWithErrors {
        if let Some(warning) = warnings.first() {
            return Err(format!("{} ({})", warning.description, warning.code));
        }
        return Err(format!(
            "Windows Update завершил проверку с кодом {}.",
            status.0
        ));
    }

    let mut skipped_entries = 0;
    let mut candidates = Vec::new();
    let updates = unsafe { result.Updates() }.map_err(windows_error)?;
    let count = unsafe { updates.Count() }.map_err(windows_error)?;
    for index in 0..count {
        check_cancelled(cancelled)?;
        let candidate =
            unsafe { updates.get_Item(index) }.and_then(|update| read_update(&update, snapshot));
        match candidate {
            Ok(Some(candidate)) => candidates.push(candidate),
            Ok(None) => {}
            Err(error) => {
                skipped_entries += 1;
                add_warning(&mut warnings, error.code().0);
            }
        }
    }
    check_cancelled(cancelled)?;
    Ok(WindowsUpdateResult {
        candidates,
        is_partial: status == orcSucceededWithErrors
            || skipped_entries != 0
            || !warnings.is_empty(),
        skipped_entries,
        warnings,
        policy_note: policy_note(registry_dword),
    })
}

const POLICY: &str = r"SOFTWARE\Policies\Microsoft\Windows\WindowsUpdate";

// shortcut: reads the classic Group Policy keys (and the MDM copy of the driver exclusion) only; SearchOrderConfig and
// DriverSearching policies steer Plug and Play's automatic search, not this API search, so they are not reported.
fn policy_note(read: impl Fn(&str, &str) -> Option<u32>) -> Option<&'static str> {
    let on = |key: &str, name: &str| read(key, name) == Some(1);
    if on(POLICY, "ExcludeWUDriversInQualityUpdate")
        || on(
            r"SOFTWARE\Microsoft\PolicyManager\current\device\Update",
            "ExcludeWUDriversInQualityUpdate",
        )
    {
        return Some("Политика Windows запрещает получать драйверы из Windows Update.");
    }
    if on(POLICY, "DoNotConnectToWindowsUpdateInternetLocations") {
        return Some("Политика Windows запрещает обращаться к Windows Update в интернете.");
    }
    if on(&format!(r"{POLICY}\AU"), "UseWUServer") {
        return Some(
            "Обновления приходят с сервера организации (WSUS), а не из Windows Update: драйверов там может не быть.",
        );
    }
    None
}

fn registry_dword(key: &str, name: &str) -> Option<u32> {
    use windows_sys::Win32::System::Registry::{
        HKEY_LOCAL_MACHINE, RRF_RT_REG_DWORD, RegGetValueW,
    };
    let wide = |text: &str| text.encode_utf16().chain([0]).collect::<Vec<u16>>();
    let (key, name) = (wide(key), wide(name));
    let (mut value, mut size) = (0u32, 4u32);
    let status = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            key.as_ptr(),
            name.as_ptr(),
            RRF_RT_REG_DWORD,
            std::ptr::null_mut(),
            (&raw mut value).cast(),
            &mut size,
        )
    };
    (status == 0).then_some(value)
}

fn search_warnings(result: &ISearchResult) -> Vec<UpdateWarning> {
    let mut warnings = Vec::new();
    if let Ok(collection) = unsafe { result.Warnings() } {
        let count = unsafe { collection.Count() }.unwrap_or_default().min(32);
        for index in 0..count {
            if let Ok(code) = unsafe { collection.get_Item(index).and_then(|item| item.HResult()) }
            {
                add_warning(&mut warnings, code);
            }
        }
    }
    warnings
}

fn add_warning(warnings: &mut Vec<UpdateWarning>, code: i32) {
    if code == 0 || warnings.len() >= 8 {
        return;
    }
    let code = code as u32;
    let text = format!("0x{code:08X}");
    if !warnings.iter().any(|entry| entry.code == text) {
        warnings.push(UpdateWarning {
            code: text,
            description: diagnostic_label(code)
                .unwrap_or("Windows Update сообщил о проблеме при поиске."),
        });
    }
}

fn read_update(
    update: &IUpdate,
    snapshot: &InventorySnapshot,
) -> windows::core::Result<Option<DriverCandidate>> {
    unsafe {
        let driver = update.cast::<IWindowsDriverUpdate>()?;
        let id = optional_text(driver.DriverHardwareID())?;
        let driver_class = optional_text(driver.DriverClass())?;
        if is_firmware(driver_class.as_deref(), id.as_deref()) {
            return Ok(None);
        }

        let mut ids = Vec::new();
        ids.extend(id);
        if let Some(bundle) = optional(driver.cast::<IWindowsDriverUpdate4>())?
            && let Some(entries) = optional(bundle.WindowsDriverUpdateEntries())?
        {
            for index in 0..entries.Count()? {
                let entry = entries.get_Item(index)?;
                let id = optional_text(entry.DriverHardwareID())?;
                let class = optional_text(entry.DriverClass())?;
                if is_firmware(class.as_deref(), id.as_deref()) {
                    return Ok(None);
                }
                ids.extend(id);
            }
        }

        let is_optional = match optional(driver.cast::<IWindowsDriverUpdate3>())? {
            Some(driver) => optional(driver.BrowseOnly())?.map(|value| value.as_bool()),
            None => None,
        };
        let matches: Vec<_> = snapshot
            .devices
            .iter()
            .filter_map(|device| {
                ids.iter()
                    .filter_map(|id| find_match(device, Some(id), &[]))
                    .min_by_key(|evidence| evidence.kind)
            })
            .collect();

        let identity = update.Identity().ok().and_then(|identity| {
            let id = identity.UpdateID().ok()?.to_string().to_ascii_lowercase();
            let revision = identity.RevisionNumber().ok()?;
            valid_update_id(&id).then_some((id, revision))
        });
        let packages = if identity.is_some() && !matches.is_empty() {
            update_packages(update)
        } else {
            Vec::new()
        };
        let automatic = driver
            .cast::<IWindowsDriverUpdate5>()
            .ok()
            .and_then(|entry| entry.AutoSelection().ok())
            .and_then(|mode| match mode.0 {
                value if value == asLetWindowsUpdateDecide.0 => {
                    Some(UpdateSelection::WindowsPolicy)
                }
                value if value == asAutoSelectIfDownloaded.0 => Some(UpdateSelection::IfDownloaded),
                value if value == asNeverAutoSelect.0 => Some(UpdateSelection::Never),
                value if value == asAlwaysAutoSelect.0 => Some(UpdateSelection::Always),
                _ => None,
            });
        let severity = update.MsrcSeverity().ok().and_then(|value| {
            match value.to_string().trim().to_ascii_lowercase().as_str() {
                "critical" => Some("critical"),
                "important" => Some("important"),
                "moderate" => Some("moderate"),
                "low" => Some("low"),
                _ => None,
            }
        });
        Ok(Some(DriverCandidate {
            source: DriverCandidateSource::WindowsUpdate,
            key: identity
                .as_ref()
                .map(|(id, revision)| format!("{id}:{revision}")),
            update_id: identity.map(|(id, _)| id),
            packages,
            title: update.Title()?.to_string(),
            provider: optional_text(driver.DriverProvider())?,
            // Windows Update reports the date, while the numeric version comes from the INF.
            version: None,
            date: optional(driver.DriverVerDate())?.and_then(update_date),
            // shortcut: the size is WUA's MaxDownloadSize for the whole update (largest possible download, all files), not the one CAB the app fetches; measure the chosen file (HEAD) if the owner wants it exact.
            size: update
                .MaxDownloadSize()
                .ok()
                .as_ref()
                .and_then(download_size),
            driver_class,
            is_optional,
            auto_selection: automatic,
            security_severity: severity,
            matches,
        }))
    }
}

pub(crate) fn valid_update_id(value: &str) -> bool {
    value.len() == 36
        && value.bytes().enumerate().all(|(index, byte)| {
            if matches!(index, 8 | 13 | 18 | 23) {
                byte == b'-'
            } else {
                byte.is_ascii_hexdigit()
            }
        })
}

fn update_packages(update: &IUpdate) -> Vec<UpdatePackage> {
    let mut packages = Vec::new();
    let mut visited = std::collections::HashSet::new();
    let mut updates = vec![update.clone()];
    if let Ok(children) = unsafe { update.BundledUpdates() } {
        for index in 0..unsafe { children.Count() }.unwrap_or_default().min(32) {
            if let Ok(child) = unsafe { children.get_Item(index) } {
                updates.push(child);
            }
        }
    }
    for update in updates {
        let Ok(contents) = (unsafe { update.DownloadContents() }) else {
            continue;
        };
        for index in 0..unsafe { contents.Count() }.unwrap_or_default().min(32) {
            let Ok(item) = (unsafe { contents.get_Item(index) }) else {
                continue;
            };
            if item
                .cast::<IUpdateDownloadContent2>()
                .ok()
                .and_then(|item| unsafe { item.IsDeltaCompressedContent() }.ok())
                .is_some_and(|value| value.as_bool())
            {
                continue;
            }
            let Ok(value) = (unsafe { item.DownloadUrl() }) else {
                continue;
            };
            if let Some((name, url)) = crate::packages::windows_update_package(&value.to_string())
                && visited.insert(url.clone())
            {
                packages.push(UpdatePackage::new(name, url));
            }
        }
    }
    packages
}

fn optional<T>(value: windows::core::Result<T>) -> windows::core::Result<Option<T>> {
    match value {
        Ok(value) => Ok(Some(value)),
        Err(error)
            if [
                E_NOINTERFACE,
                E_NOTIMPL,
                DISP_E_MEMBERNOTFOUND,
                DISP_E_UNKNOWNNAME,
            ]
            .contains(&error.code()) =>
        {
            Ok(None)
        }
        Err(error) => Err(error),
    }
}

fn optional_text(value: windows::core::Result<BSTR>) -> windows::core::Result<Option<String>> {
    Ok(optional(value)?
        .map(|text| text.to_string())
        .filter(|text| !text.trim().is_empty()))
}

/// WUA's MaxDownloadSize as bytes: only a positive whole number up to `MAX_UPDATE_SIZE`; anything else is unknown.
fn download_size(value: &DECIMAL) -> Option<u64> {
    // SAFETY: both unions are plain integers of the same size, every bit pattern is valid.
    let (sign, scale, low) = unsafe {
        (
            value.Anonymous1.Anonymous.sign,
            value.Anonymous1.Anonymous.scale,
            value.Anonymous2.Lo64,
        )
    };
    (sign == 0 && scale == 0 && value.Hi32 == 0 && (1..=MAX_UPDATE_SIZE).contains(&low))
        .then_some(low)
}

fn update_date(value: f64) -> Option<String> {
    let mut date = SYSTEMTIME::default();
    if !value.is_finite()
        || unsafe { VariantTimeToSystemTime(value, &mut date) } == 0
        || date.wYear < 1900
    {
        return None;
    }
    let date_time = time::Date::from_calendar_date(
        date.wYear.into(),
        u8::try_from(date.wMonth).ok()?.try_into().ok()?,
        u8::try_from(date.wDay).ok()?,
    )
    .ok()?
    .with_hms_milli(
        u8::try_from(date.wHour).ok()?,
        u8::try_from(date.wMinute).ok()?,
        u8::try_from(date.wSecond).ok()?,
        date.wMilliseconds,
    )
    .ok()?;
    date_time
        .format(time::macros::format_description!(
            "[year]-[month]-[day]T[hour]:[minute]:[second].[subsecond digits:3]"
        ))
        .ok()
}

fn windows_error(error: windows::core::Error) -> String {
    let code = error.code().0 as u32;
    format!(
        "{} (0x{code:08X})",
        diagnostic_label(code).unwrap_or("Windows Update не смог завершить проверку.")
    )
}

fn diagnostic_label(code: u32) -> Option<&'static str> {
    Some(match code {
        0x8024_0025 | 0x8024_002F => "Проверку Windows Update ограничивает политика устройства.",
        0x8024_002E => "Политика устройства запрещает обращение к этому серверу обновлений.",
        0x8024_401B => "Прокси-сервер требует аутентификации для доступа к Windows Update.",
        0x8024_402C => "Windows Update не смог определить адрес сервера обновлений или прокси.",
        0x8024_0021 | 0x8024_401C => "Истекло время ожидания Windows Update.",
        0x8024_0001 | 0x8024_001E => "Служба Windows Update недоступна.",
        _ => return None,
    })
}

pub fn is_firmware(driver_class: Option<&str>, hardware_id: Option<&str>) -> bool {
    driver_class.is_some_and(|class| class.eq_ignore_ascii_case("Firmware"))
        || hardware_id
            .and_then(|id| id.get(..5))
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case("UEFI\\"))
}

pub fn find_match(
    device: &Device,
    hardware_id: Option<&str>,
    compatible_ids: &[String],
) -> Option<DriverCandidateMatch> {
    if !device.is_present || device.class_guid.eq_ignore_ascii_case(FIRMWARE_GUID) {
        return None;
    }
    let hardware = |id: &str| {
        device
            .hardware_ids
            .iter()
            .any(|value| value.eq_ignore_ascii_case(id))
    };
    let compatible = |id: &str| {
        device
            .compatible_ids
            .iter()
            .any(|value| value.eq_ignore_ascii_case(id))
    };
    let evidence = |id: &str, kind| DriverCandidateMatch {
        instance_id: device.instance_id.clone(),
        device_name: device.name.clone(),
        hardware_identifier: id.to_owned(),
        kind,
    };
    if let Some(id) = hardware_id.filter(|id| !id.trim().is_empty()) {
        if hardware(id) {
            return Some(evidence(id, DriverCandidateMatchKind::HardwareId));
        }
        if compatible(id) {
            return Some(evidence(id, DriverCandidateMatchKind::CompatibleId));
        }
    }
    compatible_ids
        .iter()
        .find(|id| !id.trim().is_empty() && (hardware(id) || compatible(id)))
        .map(|id| evidence(id, DriverCandidateMatchKind::CompatibleId))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn download_size_reads_only_positive_whole_bytes() {
        let decimal = |low: u64, scale: u8, sign: u8, hi: u32, reserved: u16| {
            let mut value = DECIMAL {
                wReserved: reserved,
                ..Default::default()
            };
            value.Anonymous1.Anonymous.scale = scale;
            value.Anonymous1.Anonymous.sign = sign;
            value.Hi32 = hi;
            value.Anonymous2.Lo64 = low;
            value
        };
        assert_eq!(
            download_size(&decimal(40_265_318, 0, 0, 0, 0)),
            Some(40_265_318)
        );
        assert_eq!(
            download_size(&decimal(MAX_UPDATE_SIZE, 0, 0, 0, 0)),
            Some(MAX_UPDATE_SIZE)
        );
        // A DECIMAL carried by a VARIANT holds VT_DECIMAL (14) in wReserved; the field is ignored.
        assert_eq!(
            download_size(&decimal(40_265_318, 0, 0, 0, 14)),
            Some(40_265_318)
        );
        assert_eq!(download_size(&decimal(0, 0, 0, 0, 0)), None);
        assert_eq!(
            download_size(&decimal(MAX_UPDATE_SIZE + 1, 0, 0, 0, 0)),
            None
        );
        assert_eq!(download_size(&decimal(1, 0, 0x80, 0, 0)), None);
        assert_eq!(download_size(&decimal(1, 1, 0, 0, 0)), None);
        assert_eq!(download_size(&decimal(1, 0, 0, 1, 0)), None);
    }

    #[test]
    fn policy_note_names_the_strongest_blocking_policy() {
        let set = |values: &'static [(&'static str, u32)]| {
            move |key: &str, name: &str| {
                values
                    .iter()
                    .find(|(path, _)| *path == format!(r"{key}\{name}"))
                    .map(|(_, value)| *value)
            }
        };
        assert_eq!(policy_note(set(&[])), None);
        let off = set(&[(
            r"SOFTWARE\Policies\Microsoft\Windows\WindowsUpdate\AU\UseWUServer",
            0,
        )]);
        assert_eq!(policy_note(off), None);
        let note = policy_note(set(&[
            (
                r"SOFTWARE\Policies\Microsoft\Windows\WindowsUpdate\AU\UseWUServer",
                1,
            ),
            (
                r"SOFTWARE\Microsoft\PolicyManager\current\device\Update\ExcludeWUDriversInQualityUpdate",
                1,
            ),
        ]));
        assert!(note.unwrap().contains("запрещает получать драйверы"));
        let note = policy_note(set(&[(
            r"SOFTWARE\Policies\Microsoft\Windows\WindowsUpdate\AU\UseWUServer",
            1,
        )]));
        assert!(note.unwrap().contains("WSUS"));
        assert!(policy_note(registry_dword).is_none_or(|note| !note.is_empty()));
    }

    #[test]
    fn same_filename_packages_have_distinct_keys_without_exposing_urls() {
        let package = |url| {
            let (name, url) = crate::packages::windows_update_package(url).unwrap();
            UpdatePackage::new(name, url)
        };
        let first = package("https://download.windowsupdate.com/a/driver.cab");
        let equivalent = package("http://download.windowsupdate.com/a/driver.cab#fragment");
        let second = package("https://download.windowsupdate.com/b/driver.cab");
        assert_eq!(first.name, second.name);
        assert_eq!(first.package_key, equivalent.package_key);
        assert_ne!(first.package_key, second.package_key);
        let serialized = serde_json::to_value(&first).unwrap();
        assert_eq!(serialized["packageKey"], first.package_key);
        assert!(serialized.get("url").is_none());
    }

    #[test]
    fn warnings_keep_distinct_hresult_codes_with_bounded_output() {
        let mut warnings = Vec::new();
        add_warning(&mut warnings, 0x8024_401B_u32 as i32);
        add_warning(&mut warnings, 0x8024_401B_u32 as i32);
        add_warning(&mut warnings, 0);
        assert_eq!(warnings.len(), 1);
        assert_eq!(warnings[0].code, "0x8024401B");
        assert!(warnings[0].description.contains("Прокси"));
        for code in 1..16 {
            add_warning(&mut warnings, code);
        }
        assert_eq!(warnings.len(), 8);
        assert!(diagnostic_label(0x8024_002F).is_some_and(|label| label.contains("политика")));
    }

    #[test]
    fn match_ranks_exact_evidence_and_excludes_firmware_and_absent_devices() {
        let mut device = Device {
            instance_id: "DEVICE_ID".into(),
            name: "Device".into(),
            class_name: "System".into(),
            class_guid: "00000000-0000-0000-0000-000000000000".into(),
            manufacturer: None,
            driver_provider: None,
            driver_version: None,
            driver_date: None,
            driver_inf_path: None,
            hardware_ids: vec!["PCI\\VEN_1234".into()],
            compatible_ids: vec!["PCI\\CC_1234".into()],
            is_present: true,
            problem_code: None,
            parent_instance_id: None,
            service: None,
            matching_device_id: None,
        };
        let exact = find_match(&device, Some("pci\\ven_1234"), &[]).unwrap();
        assert_eq!(exact.kind, DriverCandidateMatchKind::HardwareId);
        assert_eq!(exact.hardware_identifier, "pci\\ven_1234");
        let compatible = find_match(&device, Some("pci\\cc_1234"), &[]).unwrap();
        assert_eq!(compatible.kind, DriverCandidateMatchKind::CompatibleId);
        let from_inf = find_match(&device, None, &["PCI\\VEN_1234".into()]).unwrap();
        assert_eq!(from_inf.kind, DriverCandidateMatchKind::CompatibleId);
        assert!(find_match(&device, Some("DEVICE_ID"), &[]).is_none());

        device.is_present = false;
        assert!(find_match(&device, Some("PCI\\VEN_1234"), &[]).is_none());
        device.is_present = true;
        device.class_guid = FIRMWARE_GUID.into();
        assert!(find_match(&device, Some("PCI\\VEN_1234"), &[]).is_none());
        assert!(is_firmware(None, Some("uefi\\TEST")));
        assert!(is_firmware(Some("firmware"), None));
        assert!(!is_firmware(Some("System"), Some("UEFI")));
    }

    #[test]
    fn cancelled_search_exits_before_contacting_windows_update() {
        let snapshot = crate::inventory::scan().unwrap();
        let result = search_cancellable(&snapshot, &AtomicBool::new(true));
        assert_eq!(result.err().as_deref(), Some(CANCELLED));
    }
}
