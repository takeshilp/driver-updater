use super::restore_process::{RestoreOutcome, RestoreRequest};
use crate::inventory::{Device, InventorySnapshot};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum DriverAction {
    Update,
    Restore,
    SystemRollback,
}

#[derive(Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum ExpectedDriver {
    Oem {
        fingerprint: String,
    },
    Inbox {
        inf: String,
        anchor: super::recovery::InboxAnchor,
    },
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct PendingDriver {
    previous_inf: String,
    expected: ExpectedDriver,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct DriverChange {
    #[serde(skip_deserializing, skip_serializing_if = "Option::is_none")]
    history_id: Option<String>,
    action: DriverAction,
    outcome: RestoreOutcome,
    previous_version: String,
    selected_version: String,
    time: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pending: Option<PendingDriver>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    confirmed_at: Option<DateTime<Utc>>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ChangeResult {
    outcome: RestoreOutcome,
    history_saved: bool,
    history_id: Option<String>,
}

pub(crate) fn launch(
    request: RestoreRequest,
    action: DriverAction,
    selected_version: Option<String>,
    expected: Option<ExpectedDriver>,
) -> Result<ChangeResult, String> {
    let work = request.work.clone();
    let device = request.instance_id.clone();
    let previous_version = request.current_version.clone();
    let previous_inf = request.current_inf.clone();
    let outcome = request.launch()?;
    let selected_version = selected_version
        .or_else(|| {
            if !matches!(outcome, RestoreOutcome::Applied | RestoreOutcome::Partial) {
                return None;
            }
            crate::inventory::scan()
                .ok()?
                .devices
                .into_iter()
                .find(|candidate| {
                    candidate.is_present && candidate.instance_id.eq_ignore_ascii_case(&device)
                })?
                .driver_version
        })
        .unwrap_or_default();
    let change = DriverChange {
        history_id: None,
        action,
        outcome,
        previous_version,
        selected_version,
        time: Utc::now(),
        pending: expected
            .filter(|_| outcome == RestoreOutcome::RestartRequired)
            .map(|expected| PendingDriver {
                previous_inf,
                expected,
            }),
        confirmed_at: None,
    };
    let record_skipped = matches!(
        outcome,
        RestoreOutcome::Cancelled | RestoreOutcome::NoBackup
    );
    let history_id = (!record_skipped)
        .then(|| save(&work, &device, &change).ok())
        .flatten();
    Ok(ChangeResult {
        outcome,
        history_saved: record_skipped || history_id.is_some(),
        history_id,
    })
}

fn history_key(root: &Path, device: &str) -> PathBuf {
    root.join(hex::encode(Sha256::digest(device.to_ascii_uppercase())))
}

fn save(work: &Path, device: &str, change: &DriverChange) -> Result<String, String> {
    let root = crate::packages::work_directory(&work.join("history"))?;
    let device_dir = crate::packages::work_directory(&history_key(&root, device))?;
    let temp = staged_event(&device_dir, change)?;
    let suffix = temp
        .path()
        .file_name()
        .and_then(|name| name.to_str())
        .and_then(|name| name.strip_prefix(".pending-"))
        .ok_or("Неверное имя записи истории.")?
        .to_owned();
    let target = device_dir.join(format!("event-{suffix}.json"));
    temp.persist_noclobber(target).map_err(error)?;
    Ok(suffix)
}

fn staged_event(
    directory: &Path,
    change: &DriverChange,
) -> Result<tempfile::NamedTempFile, String> {
    let mut temp = tempfile::Builder::new()
        .prefix(".pending-")
        .tempfile_in(directory)
        .map_err(error)?;
    serde_json::to_writer(&mut temp, change).map_err(error)?;
    temp.flush().map_err(error)?;
    temp.as_file().sync_all().map_err(error)?;
    Ok(temp)
}

fn events(work: &Path, device: &str) -> Result<Vec<(PathBuf, DriverChange)>, String> {
    let root = work.join("history");
    let device_dir = history_key(&root, device);
    for directory in [&root, &device_dir] {
        match crate::packages::checked_metadata(directory)? {
            Some(entry) if entry.is_dir() => {}
            None => return Ok(Vec::new()),
            Some(_) => return Err("Путь истории драйверов не является папкой.".into()),
        }
    }
    let mut entries = Vec::new();
    for file in fs::read_dir(device_dir).map_err(error)? {
        let path = file.map_err(error)?.path();
        let Some(history_id) = path
            .file_name()
            .and_then(|name| name.to_str())
            .and_then(|name| name.strip_prefix("event-"))
            .and_then(|name| name.strip_suffix(".json"))
        else {
            continue;
        };
        if !crate::packages::checked_metadata(&path)
            .ok()
            .flatten()
            .is_some_and(|entry| entry.is_file() && entry.len() <= 8192)
        {
            continue;
        }
        let Ok(file) = fs::File::open(&path) else {
            continue;
        };
        if let Ok(mut entry) = serde_json::from_reader::<_, DriverChange>(file.take(8192)) {
            entry.history_id = Some(history_id.to_owned());
            entries.push((path, entry));
        }
    }
    entries.sort_by(|(left_path, left), (right_path, right)| {
        right.time.cmp(&left.time).then(left_path.cmp(right_path))
    });
    Ok(entries)
}

pub(crate) fn reconcile_all(work: &Path, snapshot: &InventorySnapshot) {
    for device in snapshot.devices.iter().filter(|device| device.is_present) {
        if let Ok(mut history) = events(work, &device.instance_id) {
            let _ = reconcile(work, snapshot, device, &mut history);
        }
    }
}

pub(crate) fn list(
    work: &Path,
    instance_id: &str,
    snapshot: Option<&InventorySnapshot>,
) -> Result<Vec<DriverChange>, String> {
    let mut history = events(work, instance_id)?;
    if let Some(snapshot) = snapshot {
        if let Some(device) = snapshot
            .devices
            .iter()
            .find(|device| device.instance_id.eq_ignore_ascii_case(instance_id))
        {
            reconcile(work, snapshot, device, &mut history)?;
        }
    }
    Ok(history.into_iter().map(|(_, entry)| entry).collect())
}

fn reconcile(
    work: &Path,
    snapshot: &InventorySnapshot,
    device: &Device,
    history: &mut [(PathBuf, DriverChange)],
) -> Result<(), String> {
    let Some((path, change)) = history.first_mut() else {
        return Ok(());
    };
    let Some(pending) = change.pending.as_ref() else {
        return Ok(());
    };
    let Some(selected) = super::parse_version(&change.selected_version) else {
        return Ok(());
    };
    if change.outcome != RestoreOutcome::RestartRequired
        || snapshot.captured_at < change.time
        || !restarted_since(change.time, Utc::now(), unsafe {
            windows_sys::Win32::System::SystemInformation::GetTickCount64()
        })
        || !device.is_present
        || device.problem_code != Some(0)
        || device
            .driver_version
            .as_deref()
            .and_then(super::parse_version)
            != Some(selected)
    {
        return Ok(());
    }
    let Some(inf) = device.driver_inf_path.as_deref() else {
        return Ok(());
    };
    if inf.eq_ignore_ascii_case(&pending.previous_inf)
        && change.previous_version == change.selected_version
    {
        return Ok(());
    }
    if !matches_driver(work, snapshot, device, inf, &pending.expected) {
        return Ok(());
    }

    let mut confirmed = DriverChange {
        history_id: None,
        action: change.action,
        outcome: RestoreOutcome::Applied,
        previous_version: change.previous_version.clone(),
        selected_version: change.selected_version.clone(),
        time: change.time,
        pending: None,
        confirmed_at: Some(snapshot.captured_at),
    };
    let directory = path.parent().ok_or("Папка истории недоступна.")?;
    staged_event(directory, &confirmed)?
        .persist(&*path)
        .map_err(error)?;
    confirmed.history_id = change.history_id.take();
    *change = confirmed;
    Ok(())
}

fn restarted_since(event: DateTime<Utc>, now: DateTime<Utc>, uptime_ms: u64) -> bool {
    let Ok(uptime_ms) = i64::try_from(uptime_ms) else {
        return false;
    };
    // Tick count includes sleep and hibernation, which should not clear a restart requirement.
    now.timestamp_millis().saturating_sub(uptime_ms) > event.timestamp_millis().saturating_add(100)
}

fn matches_driver(
    work: &Path,
    snapshot: &InventorySnapshot,
    device: &Device,
    inf: &str,
    expected: &ExpectedDriver,
) -> bool {
    match expected {
        ExpectedDriver::Inbox {
            inf: expected_inf,
            anchor,
        } => {
            inf.eq_ignore_ascii_case(expected_inf)
                && super::recovery::inbox_anchor(
                    &device.instance_id,
                    inf,
                    device.driver_version.as_deref().unwrap_or(""),
                    true,
                )
                .is_ok_and(|(actual, _)| &actual == anchor)
        }
        ExpectedDriver::Oem { fingerprint } => {
            if super::rollback_state(Some(inf), |_| true) != "source_available" {
                return false;
            }
            let Some(source) = super::oem_source(inf) else {
                return false;
            };
            crate::packages::inspect(&source, &work.join("packages"), snapshot).is_ok_and(
                |report| {
                    report.drivers.iter().any(|driver| {
                        driver.files_verified
                            && driver.issues.is_empty()
                            && driver
                                .class_guid
                                .as_deref()
                                .is_some_and(|class| super::same_class(class, &device.class_guid))
                            && driver.candidates.iter().any(|target| {
                                target.match_kind == "hardware"
                                    && target.instance_id.eq_ignore_ascii_case(&device.instance_id)
                            })
                            && super::package_fingerprint(driver)
                                .is_ok_and(|actual| actual == *fingerprint)
                    })
                },
            )
        }
    }
}

pub(crate) fn diagnostics(
    work: &Path,
    instance_id: &str,
) -> Result<Vec<serde_json::Value>, String> {
    Ok(events(work, instance_id)?.into_iter().take(50).map(|(_, entry)| {
        serde_json::json!({
            "action": entry.action,
            "outcome": entry.outcome,
            "previousVersion": super::parse_version(&entry.previous_version).map(|_| entry.previous_version),
            "selectedVersion": super::parse_version(&entry.selected_version).map(|_| entry.selected_version),
            "recordedAt": entry.time,
            "confirmedAt": entry.confirmed_at,
        })
    }).collect())
}

fn error(error: impl std::fmt::Display) -> String {
    format!("Не удалось открыть историю драйверов ({error}).")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn history_persists_per_device_in_reverse_order() {
        let tmp = tempfile::tempdir().unwrap();
        let first = DriverChange {
            history_id: None,
            action: DriverAction::Update,
            outcome: RestoreOutcome::RestartRequired,
            previous_version: "1.0.0.0".into(),
            selected_version: "2.0.0.0".into(),
            time: DateTime::UNIX_EPOCH,
            pending: None,
            confirmed_at: None,
        };
        assert!(
            list(tmp.path(), "ROOT\\DEVICE\\1", None)
                .unwrap()
                .is_empty()
        );
        let first_id = save(tmp.path(), "ROOT\\DEVICE\\1", &first).unwrap();
        let other_id = save(tmp.path(), "ROOT\\DEVICE\\2", &first).unwrap();
        let second = DriverChange {
            history_id: None,
            action: DriverAction::Restore,
            outcome: RestoreOutcome::Applied,
            previous_version: first.selected_version.clone(),
            selected_version: first.previous_version.clone(),
            time: first.time + chrono::Duration::seconds(1),
            pending: None,
            confirmed_at: None,
        };
        let second_id = save(tmp.path(), "ROOT\\DEVICE\\1", &second).unwrap();
        let first_device = history_key(&tmp.path().join("history"), "ROOT\\DEVICE\\1");
        fs::write(first_device.join("event-broken.json"), b"bad").unwrap();
        fs::write(first_device.join(".pending-ignored"), b"bad").unwrap();
        let changes = list(tmp.path(), "root\\device\\1", None).unwrap();
        assert_eq!(changes.len(), 2);
        assert_eq!(changes[0].action, DriverAction::Restore);
        assert_eq!(changes[0].history_id.as_deref(), Some(second_id.as_str()));
        assert_eq!(changes[1].outcome, RestoreOutcome::RestartRequired);
        assert_eq!(changes[1].history_id.as_deref(), Some(first_id.as_str()));
        let other = list(tmp.path(), "ROOT\\DEVICE\\2", None).unwrap();
        assert_eq!(other.len(), 1);
        assert_eq!(other[0].history_id.as_deref(), Some(other_id.as_str()));
    }

    #[test]
    fn pending_change_requires_a_newer_boot() {
        let event = DateTime::from_timestamp_millis(1_000_000).unwrap();
        let now = event + chrono::Duration::seconds(60);
        assert!(!restarted_since(event, now, 61_000));
        assert!(!restarted_since(event, now, 59_999));
        assert!(restarted_since(event, now, 20_000));
        assert!(!restarted_since(event, now, u64::MAX));
    }

    #[test]
    #[ignore = "requires a before/after restart run inside Windows Sandbox"]
    fn reconciles_the_same_record_after_a_sandbox_restart() {
        assert_eq!(
            std::env::var("USERNAME").as_deref(),
            Ok("WDAGUtilityAccount")
        );
        let work = Path::new(r"C:\DriverUpdaterRestartWork");
        let marker = work.join("fixture.json");
        let snapshot = crate::inventory::scan().unwrap();
        let (device_id, history_id) = if marker.is_file() {
            let saved =
                serde_json::from_slice::<(String, String)>(&fs::read(&marker).unwrap()).unwrap();
            let mut matching = list(work, &saved.0, Some(&snapshot))
                .unwrap()
                .into_iter()
                .filter(|entry| entry.history_id.as_deref() == Some(&saved.1));
            let entry = matching
                .next()
                .expect("the same pending record survived the restart");
            assert!(matching.next().is_none());
            assert_eq!(entry.outcome, RestoreOutcome::Applied);
            assert!(entry.confirmed_at.is_some());
            println!("The same history record was confirmed after the guest restarted.");
            saved
        } else {
            let (device, inf, version, anchor) = snapshot
                .devices
                .iter()
                .find_map(|device| {
                    if !device.is_present || device.problem_code != Some(0) {
                        return None;
                    }
                    let inf = device.driver_inf_path.as_deref()?;
                    let version = device.driver_version.as_deref()?;
                    if super::super::rollback_state(Some(inf), |_| true) != "inbox_package" {
                        return None;
                    }
                    let (anchor, _) = super::super::recovery::inbox_anchor(
                        &device.instance_id,
                        inf,
                        version,
                        true,
                    )
                    .ok()?;
                    Some((device, inf, version, anchor))
                })
                .expect("a stable built-in Windows driver");
            let change = DriverChange {
                history_id: None,
                action: DriverAction::Restore,
                outcome: RestoreOutcome::RestartRequired,
                previous_version: String::new(),
                selected_version: version.to_owned(),
                time: Utc::now(),
                pending: Some(PendingDriver {
                    previous_inf: "previous-fixture.inf".into(),
                    expected: ExpectedDriver::Inbox {
                        inf: inf.to_owned(),
                        anchor,
                    },
                }),
                confirmed_at: None,
            };
            fs::create_dir(work).unwrap();
            let id = save(work, &device.instance_id, &change).unwrap();
            let fresh = crate::inventory::scan().unwrap();
            let entries = list(work, &device.instance_id, Some(&fresh)).unwrap();
            assert_eq!(entries[0].outcome, RestoreOutcome::RestartRequired);
            assert!(entries[0].confirmed_at.is_none());
            println!("History remained pending before the guest restarted.");
            (device.instance_id.clone(), id)
        };
        if !marker.is_file() {
            fs::write(
                marker,
                serde_json::to_vec(&(device_id, history_id)).unwrap(),
            )
            .unwrap();
        }
    }
}
