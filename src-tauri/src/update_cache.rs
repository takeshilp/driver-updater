//! The last complete Windows Update result, shown at the next start (`<work>/updates-cache.json`).
//!
//! The cache is display only. It must never be put into `CheckedView`: every action on an update goes through
//! `find_update`, which reads only a fresh search result. The stored type has no package, URL or update id field,
//! so none can be written or read back.

use crate::inventory::InventorySnapshot;
use crate::updates::{DriverCandidate, DriverCandidateMatch, UpdateSelection, WindowsUpdateResult};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::io::Read;
use std::path::Path;
use time::{Duration, OffsetDateTime};

const FILE: &str = "updates-cache.json";
const VERSION: u32 = 1;
// shortcut: fixed bounds (500 rows, 128 matches, 512 chars, 1 MiB) sized for real results; a larger result is not shown, raise them if a real PC hits them.
const LIMIT: u64 = 1024 * 1024;
const MAX_CANDIDATES: usize = 500;
const MAX_MATCHES: usize = 128;
const MAX_TEXT: usize = 512;
const MAX_AGE: Duration = Duration::days(30);
const MAX_FUTURE: Duration = Duration::minutes(5);

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct UpdateCache {
    version: u32,
    #[serde(with = "time::serde::rfc3339")]
    checked_at: OffsetDateTime,
    windows_version: String,
    device_fingerprint: String,
    candidates: Vec<CachedCandidate>,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct CachedCandidate {
    key: Option<String>,
    title: String,
    provider: Option<String>,
    date: Option<String>,
    #[serde(default)]
    size: Option<u64>,
    driver_class: Option<String>,
    is_optional: Option<bool>,
    auto_selection: Option<UpdateSelection>,
    security_severity: Option<String>,
    matches: Vec<DriverCandidateMatch>,
}

impl From<&DriverCandidate> for CachedCandidate {
    fn from(candidate: &DriverCandidate) -> Self {
        Self {
            key: candidate.key.clone(),
            title: candidate.title.clone(),
            provider: candidate.provider.clone(),
            date: candidate.date.clone(),
            size: candidate.size,
            driver_class: candidate.driver_class.clone(),
            is_optional: candidate.is_optional,
            auto_selection: candidate.auto_selection,
            security_severity: candidate.security_severity.map(str::to_owned),
            matches: candidate.matches.clone(),
        }
    }
}

impl CachedCandidate {
    fn valid(&self) -> bool {
        let short = |text: &str| text.chars().count() <= MAX_TEXT;
        let optional = |text: &Option<String>| text.as_deref().is_none_or(short);
        self.key
            .as_deref()
            .is_none_or(|key| short(key) && crate::update_rules::validate_key(key).is_ok())
            && self
                .security_severity
                .as_deref()
                .is_none_or(|value| matches!(value, "critical" | "important" | "moderate" | "low"))
            && self
                .size
                .is_none_or(|size| (1..=crate::updates::MAX_UPDATE_SIZE).contains(&size))
            && short(&self.title)
            && optional(&self.provider)
            && optional(&self.date)
            && optional(&self.driver_class)
            && self.matches.len() <= MAX_MATCHES
            && self.matches.iter().all(|item| {
                short(&item.instance_id)
                    && short(&item.device_name)
                    && short(&item.hardware_identifier)
            })
    }
}

/// Hashes the driver state of the devices the candidates matched, so a driver change or an unplugged
/// matched device drops the cache, while an unrelated device does not.
fn fingerprint(snapshot: &InventorySnapshot, candidates: &[CachedCandidate]) -> String {
    let ids: BTreeSet<String> = candidates
        .iter()
        .flat_map(|candidate| &candidate.matches)
        .map(|item| item.instance_id.to_ascii_uppercase())
        .collect();
    let entries: Vec<_> = ids
        .into_iter()
        .map(|id| {
            let state = snapshot
                .devices
                .iter()
                .find(|device| device.is_present && device.instance_id.eq_ignore_ascii_case(&id))
                .map(|device| (&device.driver_inf_path, &device.driver_version));
            (id, state)
        })
        .collect();
    let bytes = serde_json::to_vec(&entries).unwrap_or_default();
    hex::encode(Sha256::digest(bytes))
}

pub(crate) fn save(
    work: &Path,
    snapshot: &InventorySnapshot,
    result: &WindowsUpdateResult,
) -> Result<(), String> {
    // A partial result must not overwrite a good complete cache.
    if result.is_partial {
        return Ok(());
    }
    let candidates: Vec<CachedCandidate> = result.candidates.iter().map(Into::into).collect();
    let cache = UpdateCache {
        version: VERSION,
        checked_at: OffsetDateTime::now_utc(),
        windows_version: snapshot.computer.windows_version.clone(),
        device_fingerprint: fingerprint(snapshot, &candidates),
        candidates,
    };
    let target = work.join(FILE);
    crate::packages::checked_metadata(&target)?;
    let value = serde_json::to_value(&cache).map_err(|error| error.to_string())?;
    crate::inventory::write_report_content(&value, &target).map_err(|error| error.to_string())
}

/// Returns the cache only when it is intact and still describes this computer; any failure gives `None`.
pub(crate) fn load(work: &Path, snapshot: &InventorySnapshot) -> Option<UpdateCache> {
    let target = work.join(FILE);
    let metadata = crate::packages::checked_metadata(&target).ok()??;
    if !metadata.is_file() || metadata.len() > LIMIT {
        return None;
    }
    let mut bytes = Vec::new();
    std::fs::File::open(&target)
        .ok()?
        .take(LIMIT + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.len() as u64 > LIMIT {
        return None;
    }
    let cache: UpdateCache = serde_json::from_slice(&bytes).ok()?;
    let now = OffsetDateTime::now_utc();
    (cache.version == VERSION
        && cache.windows_version == snapshot.computer.windows_version
        && cache.checked_at <= now + MAX_FUTURE
        && cache.checked_at >= now - MAX_AGE
        && cache.candidates.len() <= MAX_CANDIDATES
        && cache.candidates.iter().all(CachedCandidate::valid)
        && cache.device_fingerprint == fingerprint(snapshot, &cache.candidates))
    .then_some(cache)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::inventory::{ComputerProfile, Device};
    use crate::updates::{DriverCandidateMatchKind, DriverCandidateSource, UpdatePackage};
    use serde_json::{Value, json};

    const KEY: &str = "ca1950c6-f57b-4c6d-ae0e-cd6d00769021:3";
    const DEVICE: &str = "PCI\\VEN_8086&DEV_15F3\\1";

    fn device(id: &str, version: &str) -> Device {
        Device {
            instance_id: id.into(),
            name: "Intel Ethernet".into(),
            class_name: "Net".into(),
            class_guid: "00000000-0000-0000-0000-000000000000".into(),
            manufacturer: None,
            driver_provider: None,
            driver_version: Some(version.into()),
            driver_date: None,
            driver_inf_path: None,
            hardware_ids: vec!["PCI\\VEN_8086&DEV_15F3".into()],
            compatible_ids: Vec::new(),
            is_present: true,
            problem_code: None,
            parent_instance_id: None,
            service: None,
            matching_device_id: None,
        }
    }

    fn snapshot() -> InventorySnapshot {
        InventorySnapshot {
            computer: ComputerProfile {
                manufacturer: None,
                model: None,
                system_sku: None,
                windows_version: "Windows 11 (10.0.26300)".into(),
                architecture: "X64".into(),
            },
            devices: vec![device(DEVICE, "1.0.0.0")],
            captured_at: OffsetDateTime::now_utc(),
        }
    }

    fn result(partial: bool) -> WindowsUpdateResult {
        let (name, url) = crate::packages::windows_update_package(
            "https://download.windowsupdate.com/a/driver.cab",
        )
        .unwrap();
        WindowsUpdateResult {
            candidates: vec![DriverCandidate {
                source: DriverCandidateSource::WindowsUpdate,
                key: Some(KEY.into()),
                update_id: Some(KEY.split(':').next().unwrap().into()),
                packages: vec![UpdatePackage {
                    name,
                    package_key: "key-of-the-package".into(),
                    url,
                }],
                title: "Intel - Net - 2.0.0.0".into(),
                provider: Some("Intel".into()),
                version: None,
                date: Some("2025-03-01T00:00:00.000".into()),
                size: Some(40_265_318),
                driver_class: Some("Net".into()),
                is_optional: Some(true),
                auto_selection: Some(UpdateSelection::Never),
                security_severity: None,
                matches: vec![DriverCandidateMatch {
                    instance_id: DEVICE.into(),
                    device_name: "Intel Ethernet".into(),
                    hardware_identifier: "PCI\\VEN_8086&DEV_15F3".into(),
                    kind: DriverCandidateMatchKind::HardwareId,
                }],
            }],
            is_partial: partial,
            skipped_entries: 0,
            warnings: Vec::new(),
            policy_note: None,
        }
    }

    fn saved() -> tempfile::TempDir {
        let work = tempfile::tempdir().unwrap();
        save(work.path(), &snapshot(), &result(false)).unwrap();
        work
    }

    /// Rewrites the cache file after `edit` changed its JSON.
    fn edit(work: &Path, change: impl FnOnce(&mut Value)) {
        let path = work.join(FILE);
        let mut value: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        change(&mut value);
        std::fs::write(path, serde_json::to_vec(&value).unwrap()).unwrap();
    }

    fn time_text(offset: Duration) -> String {
        (OffsetDateTime::now_utc() + offset)
            .format(&time::format_description::well_known::Rfc3339)
            .unwrap()
    }

    #[test]
    fn saved_cache_loads_for_the_same_devices_without_package_data() {
        let work = saved();
        let cache = load(work.path(), &snapshot()).unwrap();
        assert_eq!(cache.candidates[0].title, "Intel - Net - 2.0.0.0");
        assert_eq!(cache.candidates[0].key.as_deref(), Some(KEY));
        assert_eq!(cache.candidates[0].matches[0].instance_id, DEVICE);
        assert_eq!(cache.candidates[0].size, Some(40_265_318));
        let raw = std::fs::read_to_string(work.path().join(FILE)).unwrap();
        // The file is pretty-printed; compare without whitespace.
        let compact: String = raw.split_whitespace().collect();
        assert!(compact.contains("\"size\":40265318"));
        for forbidden in [
            "download.windowsupdate.com",
            "packageKey",
            "packages",
            "updateId",
        ] {
            assert!(!raw.contains(forbidden), "{forbidden}");
        }
        let before = std::fs::read(work.path().join(FILE)).unwrap();
        save(work.path(), &snapshot(), &result(true)).unwrap();
        assert_eq!(std::fs::read(work.path().join(FILE)).unwrap(), before);
    }

    #[test]
    fn cache_without_size_loads() {
        let work = saved();
        edit(work.path(), |v| {
            v["candidates"][0].as_object_mut().unwrap().remove("size");
        });
        let cache = load(work.path(), &snapshot()).unwrap();
        assert_eq!(cache.candidates[0].size, None);
    }

    #[test]
    fn cache_is_ignored_when_windows_or_matched_drivers_change() {
        let work = saved();
        let mut other = snapshot();
        other.devices[0].driver_version = Some("3.0.0.0".into());
        assert!(load(work.path(), &other).is_none());
        let mut other = snapshot();
        other.devices[0].is_present = false;
        assert!(load(work.path(), &other).is_none());
        let mut other = snapshot();
        other.devices[0].driver_inf_path = Some(String::new());
        assert!(load(work.path(), &other).is_none());
        let mut other = snapshot();
        other.computer.windows_version = "Windows 11 (10.0.26400)".into();
        assert!(load(work.path(), &other).is_none());
        let mut other = snapshot();
        other.devices.push(device("USB\\VID_1&PID_2\\3", "9.9"));
        assert!(load(work.path(), &other).is_some());
    }

    #[test]
    fn damaged_or_hostile_cache_is_ignored() {
        let path = |work: &tempfile::TempDir| work.path().join(FILE);
        let work = tempfile::tempdir().unwrap();
        assert!(load(work.path(), &snapshot()).is_none());
        std::fs::write(path(&work), b"not json").unwrap();
        assert!(load(work.path(), &snapshot()).is_none());
        std::fs::write(path(&work), vec![b' '; LIMIT as usize + 1]).unwrap();
        assert!(load(work.path(), &snapshot()).is_none());
        std::fs::remove_file(path(&work)).unwrap();
        std::fs::create_dir(path(&work)).unwrap();
        assert!(load(work.path(), &snapshot()).is_none());

        let hostile: [fn(&mut Value); 14] = [
            |v| v["version"] = json!(2),
            |v| v["candidates"][0]["key"] = json!("bad"),
            |v| v["candidates"][0]["securitySeverity"] = json!("__proto__"),
            |v| v["checkedAt"] = json!(time_text(Duration::days(1))),
            |v| v["checkedAt"] = json!(time_text(-Duration::days(31))),
            |v| v["candidates"][0]["title"] = json!("x".repeat(MAX_TEXT + 1)),
            |v| {
                let first = v["candidates"][0].clone();
                v["candidates"] = Value::Array(vec![first; MAX_CANDIDATES + 1]);
            },
            |v| {
                let first = v["candidates"][0]["matches"][0].clone();
                v["candidates"][0]["matches"] = Value::Array(vec![first; MAX_MATCHES + 1]);
            },
            |v| v["candidates"][0]["size"] = json!(u64::MAX),
            |v| v["candidates"][0]["size"] = json!(crate::updates::MAX_UPDATE_SIZE + 1),
            |v| v["candidates"][0]["size"] = json!(-1),
            |v| v["candidates"][0]["size"] = json!("1"),
            |v| v["candidates"][0]["size"] = json!(0),
            |v| v["candidates"][0]["size"] = json!(1.5),
        ];
        for change in hostile {
            let work = saved();
            edit(work.path(), change);
            assert!(load(work.path(), &snapshot()).is_none());
        }
    }

    #[test]
    fn unknown_fields_are_dropped() {
        let work = saved();
        edit(work.path(), |v| {
            v["candidates"][0]["packages"] = json!([{ "url": "https://x/y.cab" }]);
            v["candidates"][0]["updateId"] = json!("id");
            v["candidates"][0]["url"] = json!("https://x/y.cab");
        });
        let cache = load(work.path(), &snapshot()).unwrap();
        let text = serde_json::to_string(&cache).unwrap();
        for forbidden in ["packages", "updateId", "url", "x/y.cab"] {
            assert!(!text.contains(forbidden), "{forbidden}");
        }
    }
}
