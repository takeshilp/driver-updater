use super::restore_point::RestorePoint;
use super::restore_process::{RestoreLaunchError, RestoreOutcome, RestoreRequest};
use crate::inventory::{Device, InventorySnapshot};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::cell::OnceCell;
use std::collections::HashMap;
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

const MAX_EVENT_BYTES: u64 = 8192;
const MAX_RECENT_EVENTS: usize = 200;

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
    SystemRollback,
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
    #[serde(default)]
    boot: Option<String>,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct DriverChange {
    #[serde(skip_deserializing, skip_serializing_if = "Option::is_none")]
    history_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    instance_id: Option<String>,
    action: DriverAction,
    outcome: RestoreOutcome,
    previous_version: String,
    selected_version: String,
    #[serde(with = "time::serde::rfc3339")]
    time: OffsetDateTime,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pending: Option<PendingDriver>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "time::serde::rfc3339::option"
    )]
    confirmed_at: Option<OffsetDateTime>,
    /// The restore point the elevated child made before the change; display only.
    #[serde(
        default,
        deserialize_with = "super::restore_point::lenient",
        skip_serializing_if = "Option::is_none"
    )]
    restore_point: Option<RestorePoint>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ChangeResult {
    outcome: RestoreOutcome,
    history_saved: bool,
    history_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    restore_point: Option<RestorePoint>,
}

pub(crate) fn launch(
    mut request: RestoreRequest,
    action: DriverAction,
    selected_version: Option<String>,
    expected: Option<ExpectedDriver>,
    operation_id: Option<&str>,
) -> Result<ChangeResult, String> {
    let change = DriverChange {
        history_id: None,
        instance_id: Some(request.instance_id.clone()),
        action,
        outcome: RestoreOutcome::Started,
        previous_version: request.current_version.clone(),
        selected_version: selected_version.unwrap_or_default(),
        time: OffsetDateTime::now_utc(),
        pending: expected.map(|expected| PendingDriver {
            previous_inf: request.current_inf.clone(),
            expected,
            boot: boot_id(),
        }),
        confirmed_at: None,
        restore_point: None,
    };
    let (history_id, path) = save(&request.work, &request.instance_id, &change, operation_id)?;
    request.history_id = Some(history_id.clone());
    let outcome = resolve_launch(&request, request.launch())?;
    let saved = fs::File::open(&path).ok().and_then(|file| {
        serde_json::from_reader::<_, DriverChange>(file.take(MAX_EVENT_BYTES)).ok()
    });
    let restore_point = saved.as_ref().and_then(|entry| entry.restore_point.clone());
    let history_saved = saved.is_some_and(|entry| entry.outcome == outcome)
        || finish(
            &path,
            &request.instance_id,
            DriverChange {
                restore_point: restore_point.clone(),
                ..change
            },
            outcome,
        )
        .is_ok();
    Ok(ChangeResult {
        outcome,
        history_saved,
        history_id: Some(history_id),
        restore_point,
    })
}

fn resolve_launch(
    request: &RestoreRequest,
    result: Result<RestoreOutcome, RestoreLaunchError>,
) -> Result<RestoreOutcome, String> {
    match result {
        Ok(outcome) => Ok(outcome),
        Err(RestoreLaunchError::OutcomeUnknown(diagnostic)) => Err(diagnostic),
        Err(RestoreLaunchError::NotStarted(diagnostic)) => {
            match record_result(request, RestoreOutcome::Failed, None) {
                Ok(()) => Err(diagnostic),
                Err(history_error) => Err(format!("{diagnostic}\n{history_error}")),
            }
        }
    }
}

pub(super) fn record_result(
    request: &RestoreRequest,
    outcome: RestoreOutcome,
    point: Option<&RestorePoint>,
) -> Result<(), String> {
    let Some(id) = &request.history_id else {
        return Ok(());
    };
    let root = request.work.join("history");
    let directory = history_key(&root, &request.instance_id);
    let path = directory.join(format!("event-{id}.json"));
    for candidate in [&request.work, &root, &directory, &path] {
        if crate::packages::checked_metadata(candidate)?.is_none() {
            return Err("Исходная запись операции недоступна.".into());
        }
    }
    let file = fs::File::open(&path).map_err(error)?;
    let mut change: DriverChange =
        serde_json::from_reader(file.take(MAX_EVENT_BYTES)).map_err(error)?;
    if change.outcome != RestoreOutcome::Started
        || change.previous_version != request.current_version
    {
        return Err("Исходная запись операции изменилась.".into());
    }
    change.restore_point = point.cloned();
    finish(&path, &request.instance_id, change, outcome)
}

fn finish(
    path: &Path,
    device: &str,
    mut change: DriverChange,
    outcome: RestoreOutcome,
) -> Result<(), String> {
    change.outcome = outcome;
    if outcome != RestoreOutcome::RestartRequired {
        change.pending = None;
    }
    if change.selected_version.is_empty()
        && matches!(outcome, RestoreOutcome::Applied | RestoreOutcome::Partial)
    {
        change.selected_version = crate::inventory::scan()
            .ok()
            .and_then(|snapshot| {
                snapshot
                    .devices
                    .into_iter()
                    .find(|candidate| {
                        candidate.is_present && candidate.instance_id.eq_ignore_ascii_case(device)
                    })?
                    .driver_version
            })
            .unwrap_or_default();
    }
    replace(path, &change)
}

pub(super) fn valid_operation_id(id: &str) -> bool {
    id.len() == 32 && id.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn device_hash(device: &str) -> String {
    hex::encode(Sha256::digest(device.to_ascii_uppercase()))
}

fn history_key(root: &Path, device: &str) -> PathBuf {
    root.join(device_hash(device))
}

fn save(
    work: &Path,
    device: &str,
    change: &DriverChange,
    operation_id: Option<&str>,
) -> Result<(String, PathBuf), String> {
    if operation_id.is_some_and(|id| !valid_operation_id(id)) {
        return Err("Некорректный идентификатор установки.".into());
    }
    let root = crate::packages::work_directory(&work.join("history"))?;
    let device_dir = crate::packages::work_directory(&history_key(&root, device))?;
    let temp = staged_event(&device_dir, change)?;
    let mut random = [0; 16];
    let suffix = match operation_id {
        Some(id) => id.to_owned(),
        None => {
            getrandom::fill(&mut random).map_err(error)?;
            hex::encode(random)
        }
    };
    let target = device_dir.join(format!("event-{suffix}.json"));
    temp.persist_noclobber(&target).map_err(error)?;
    Ok((suffix, target))
}

fn replace(path: &Path, change: &DriverChange) -> Result<(), String> {
    let directory = path.parent().ok_or("Папка истории недоступна.")?;
    staged_event(directory, change)?
        .persist(path)
        .map_err(error)?;
    Ok(())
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
    if !history_directory(&root)? || !history_directory(&device_dir)? {
        return Ok(Vec::new());
    }
    let mut entries = Vec::new();
    for file in fs::read_dir(device_dir).map_err(error)? {
        let path = file.map_err(error)?.path();
        if let Some(entry) = read_event(&path) {
            entries.push((path, entry));
        }
    }
    sort_events(&mut entries);
    Ok(entries)
}

fn read_event(path: &Path) -> Option<DriverChange> {
    let history_id = path
        .file_name()?
        .to_str()?
        .strip_prefix("event-")?
        .strip_suffix(".json")?;
    if !valid_operation_id(history_id)
        || !crate::packages::checked_metadata(path)
            .ok()
            .flatten()
            .is_some_and(|entry| entry.is_file() && entry.len() <= MAX_EVENT_BYTES)
    {
        return None;
    }
    let file = fs::File::open(path).ok()?;
    let mut entry: DriverChange = serde_json::from_reader(file.take(MAX_EVENT_BYTES)).ok()?;
    entry.history_id = Some(history_id.to_owned());
    Some(entry)
}

fn sort_events(entries: &mut [(PathBuf, DriverChange)]) {
    entries.sort_by(|(left_path, left), (right_path, right)| {
        right.time.cmp(&left.time).then(left_path.cmp(right_path))
    });
}

fn history_directory(path: &Path) -> Result<bool, String> {
    match crate::packages::checked_metadata(path)? {
        Some(entry) if entry.is_dir() => Ok(true),
        None => Ok(false),
        Some(_) => Err("Путь истории драйверов не является папкой.".into()),
    }
}

pub(crate) fn reconcile_all(work: &Path, snapshot: &InventorySnapshot) {
    if !matches!(history_directory(&work.join("history")), Ok(true)) {
        return;
    }
    let boot = OnceCell::new();
    for device in snapshot.devices.iter().filter(|device| device.is_present) {
        if let Ok(mut history) = events(work, &device.instance_id) {
            reconcile(work, snapshot, device, &mut history, &boot);
        }
    }
}

pub(crate) fn list(
    work: &Path,
    instance_id: &str,
    snapshot: Option<&InventorySnapshot>,
) -> Result<Vec<DriverChange>, String> {
    list_with_boot(work, instance_id, snapshot, &OnceCell::new())
}

pub(crate) fn list_recent(
    work: &Path,
    known_instance_ids: &[String],
) -> Result<Vec<DriverChange>, String> {
    let root = work.join("history");
    if !history_directory(work)? || !history_directory(&root)? {
        return Ok(Vec::new());
    }
    let known: HashMap<_, _> = known_instance_ids
        .iter()
        .map(|id| (device_hash(id), id))
        .collect();
    let mut entries = Vec::new();
    for candidate in fs::read_dir(root).map_err(error)?.flatten() {
        let name = candidate.file_name();
        let Some(hash) = name.to_str().filter(|name| {
            name.len() == 64
                && name
                    .bytes()
                    .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        }) else {
            continue;
        };
        let directory = candidate.path();
        if !matches!(history_directory(&directory), Ok(true)) {
            continue;
        }
        let Ok(files) = fs::read_dir(directory) else {
            continue;
        };
        let known_id = known.get(hash).copied();
        for file in files.flatten() {
            let path = file.path();
            let Some(mut entry) = read_event(&path) else {
                continue;
            };
            entry.instance_id = match entry.instance_id {
                Some(id) if device_hash(&id) == hash => Some(id),
                Some(_) => None,
                None => known_id.cloned(),
            };
            // Pending reconciliation can include local INF paths.
            entry.pending = None;
            entries.push((path, entry));
            if entries.len() == MAX_RECENT_EVENTS * 2 {
                sort_events(&mut entries);
                entries.truncate(MAX_RECENT_EVENTS);
            }
        }
    }
    sort_events(&mut entries);
    entries.truncate(MAX_RECENT_EVENTS);
    Ok(entries.into_iter().map(|(_, entry)| entry).collect())
}

fn list_with_boot(
    work: &Path,
    instance_id: &str,
    snapshot: Option<&InventorySnapshot>,
    boot: &OnceCell<Option<String>>,
) -> Result<Vec<DriverChange>, String> {
    let mut history = events(work, instance_id)?;
    if let Some(snapshot) = snapshot
        && let Some(device) = snapshot
            .devices
            .iter()
            .find(|device| device.instance_id.eq_ignore_ascii_case(instance_id))
    {
        reconcile(work, snapshot, device, &mut history, boot);
    }
    Ok(history
        .into_iter()
        .map(|(_, mut entry)| {
            if entry
                .instance_id
                .as_deref()
                .is_some_and(|id| !id.eq_ignore_ascii_case(instance_id))
            {
                entry.instance_id = None;
            }
            entry
        })
        .collect())
}

fn reconcile(
    work: &Path,
    snapshot: &InventorySnapshot,
    device: &Device,
    history: &mut [(PathBuf, DriverChange)],
    boot: &OnceCell<Option<String>>,
) {
    // A newer operation that did not touch the binding cannot supersede a pending change.
    let Some((path, change)) = history.iter_mut().find(|(_, change)| {
        !matches!(
            change.outcome,
            RestoreOutcome::Cancelled | RestoreOutcome::NoBackup
        )
    }) else {
        return;
    };
    let Some(pending) = change.pending.as_ref() else {
        return;
    };
    let system_rollback = matches!(pending.expected, ExpectedDriver::SystemRollback);
    if !(change.outcome == RestoreOutcome::RestartRequired
        || (change.outcome == RestoreOutcome::Started && !system_rollback))
        || !device.is_present
        || device.problem_code != Some(0)
        || pending.boot.is_none()
        || !different_boot(
            pending.boot.as_deref(),
            boot.get_or_init(boot_id).as_deref(),
        )
    {
        return;
    }
    let Some(inf) = device.driver_inf_path.as_deref() else {
        return;
    };
    let Some(version) = device
        .driver_version
        .as_deref()
        .filter(|value| super::parse_version(value).is_some())
    else {
        return;
    };
    if inf.eq_ignore_ascii_case(&pending.previous_inf) && change.previous_version == version {
        return;
    }
    if !system_rollback
        && (super::parse_version(version) != super::parse_version(&change.selected_version)
            || !matches_driver(work, snapshot, device, inf, &pending.expected))
    {
        return;
    }

    let mut confirmed = DriverChange {
        history_id: None,
        instance_id: change.instance_id.clone(),
        action: change.action,
        outcome: RestoreOutcome::Applied,
        previous_version: change.previous_version.clone(),
        selected_version: version.to_owned(),
        time: change.time,
        pending: None,
        confirmed_at: Some(snapshot.captured_at),
        restore_point: change.restore_point.clone(),
    };
    if replace(path, &confirmed).is_ok() {
        confirmed.history_id = change.history_id.take();
        *change = confirmed;
    }
}

fn different_boot(before: Option<&str>, after: Option<&str>) -> bool {
    matches!((before, after), (Some(before), Some(after)) if before != after)
}

fn boot_id() -> Option<String> {
    use windows_sys::Win32::System::EventLog::*;
    use windows_sys::core::w;
    struct Event(EVT_HANDLE);
    impl Drop for Event {
        fn drop(&mut self) {
            if self.0 != 0 {
                unsafe { EvtClose(self.0) };
            }
        }
    }
    let query = Event(unsafe {
        EvtQuery(
            0,
            w!("System"),
            w!("*[System[Provider[@Name='Microsoft-Windows-Kernel-General'] and EventID=12]]"),
            EvtQueryChannelPath | EvtQueryReverseDirection,
        )
    });
    let mut event = Event(0);
    let mut count = 0;
    if query.0 == 0 || unsafe { EvtNext(query.0, 1, &mut event.0, 500, 0, &mut count) } == 0 {
        return None;
    }
    let mut xml = [0u8; 8192];
    let mut used = 0;
    if unsafe {
        EvtRender(
            0,
            event.0,
            EvtRenderEventXml,
            xml.len() as u32,
            xml.as_mut_ptr().cast(),
            &mut used,
            &mut count,
        )
    } == 0
    {
        return None;
    }
    Some(hex::encode(Sha256::digest(xml.get(..used as usize)?)))
}

pub(super) fn matches_driver(
    work: &Path,
    snapshot: &InventorySnapshot,
    device: &Device,
    inf: &str,
    expected: &ExpectedDriver,
) -> bool {
    match expected {
        ExpectedDriver::SystemRollback => false,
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
                            // The device is on the driver now, so the live matching ID is the truth (a compatible-ID restore).
                            && driver.candidates.iter().any(|target| {
                                super::binds(
                                    target,
                                    &device.instance_id,
                                    device.matching_device_id.as_deref(),
                                )
                            })
                            && super::package_fingerprint(driver)
                                .is_ok_and(|actual| actual == *fingerprint)
                    })
                },
            )
        }
    }
}

/// Two driver versions are the same when they are equal as four numbers, or as text when either does not parse.
pub(crate) fn same_version(left: &str, right: &str) -> bool {
    left == right
        || super::parse_version(left)
            .is_some_and(|number| Some(number) == super::parse_version(right))
}

/// The driver version of the present device with this instance id.
pub(crate) fn present_version<'a>(
    snapshot: &'a InventorySnapshot,
    instance_id: &str,
) -> Option<&'a str> {
    snapshot
        .devices
        .iter()
        .find(|device| device.is_present && device.instance_id.eq_ignore_ascii_case(instance_id))?
        .driver_version
        .as_deref()
}

/// Versions whose backup the device's journal may still need, walking `history` (newest first) up to the first confirmed change:
/// the version a started, restart-pending, partial or unexplained failed change replaced and, for a restore, the version it was
/// restoring. The match is by version only (old records keep full INF paths), so a copy of another driver with the same version is
/// kept too; over-protecting is harmless.
// shortcut: a record the reconcile never confirms (device absent, no boot id from old builds, a Started system rollback, a lost
// outcome) blocks deleting its copies until a newer confirmed change of that device; the refusal names the manual way out. Close
// such records by boot id when the binding is unchanged after a reboot if users hit it.
pub(crate) fn needed_versions<'a>(
    history: impl IntoIterator<Item = &'a DriverChange>,
    current_version: Option<&str>,
) -> Vec<String> {
    let mut needed = Vec::new();
    for change in history {
        let add = match change.outcome {
            RestoreOutcome::Applied => break,
            RestoreOutcome::Cancelled | RestoreOutcome::NoBackup | RestoreOutcome::Unchanged => {
                false
            }
            RestoreOutcome::Failed => !current_version
                .is_some_and(|current| same_version(current, &change.previous_version)),
            RestoreOutcome::Started | RestoreOutcome::RestartRequired | RestoreOutcome::Partial => {
                true
            }
        };
        if add {
            needed.push(change.previous_version.clone());
            if change.action == DriverAction::Restore {
                needed.push(change.selected_version.clone());
            }
        }
    }
    needed.retain(|version| !version.is_empty());
    needed
}

/// `needed_versions` over the reconciled journal (it may confirm records after a reboot and persists that; can take tens of seconds).
pub(crate) fn rollback_needed(
    work: &Path,
    instance_id: &str,
    snapshot: &InventorySnapshot,
) -> Result<Vec<String>, String> {
    let history = list(work, instance_id, Some(snapshot))?;
    Ok(needed_versions(
        &history,
        present_version(snapshot, instance_id),
    ))
}

/// `needed_versions` over a plain re-read of the device's event files, no reconcile: cheap, so it can run right before a delete.
/// Any file named like an event that cannot be read (a newer build's record, an oversized one) is an error, not a skipped record.
pub(crate) fn needed_versions_now(
    work: &Path,
    instance_id: &str,
    current_version: Option<&str>,
) -> Result<Vec<String>, String> {
    let root = work.join("history");
    let device_dir = history_key(&root, instance_id);
    if !history_directory(&root)? || !history_directory(&device_dir)? {
        return Ok(Vec::new());
    }
    let mut entries = Vec::new();
    for file in fs::read_dir(device_dir).map_err(error)? {
        let path = file.map_err(error)?.path();
        let named_like_an_event = path
            .file_name()
            .and_then(|name| name.to_str())
            .and_then(|name| name.strip_prefix("event-")?.strip_suffix(".json"))
            .is_some_and(valid_operation_id);
        if named_like_an_event {
            let entry = read_event(&path).ok_or("Запись журнала не читается.")?;
            entries.push((path, entry));
        }
    }
    sort_events(&mut entries);
    Ok(needed_versions(
        entries.iter().map(|(_, entry)| entry),
        current_version,
    ))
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
            "recordedAt": entry.time.format(&Rfc3339).ok(),
            "confirmedAt": entry.confirmed_at.and_then(|time| time.format(&Rfc3339).ok()),
        })
    }).collect())
}

/// Sandbox tests only: saves a `Started` event for the request, as `launch` does, so the elevated child can write its result into it.
#[cfg(test)]
pub(super) fn begin_test_event(request: &mut RestoreRequest, action: DriverAction) -> PathBuf {
    let change = DriverChange {
        history_id: None,
        instance_id: Some(request.instance_id.clone()),
        action,
        outcome: RestoreOutcome::Started,
        previous_version: request.current_version.clone(),
        selected_version: String::new(),
        time: OffsetDateTime::now_utc(),
        pending: None,
        confirmed_at: None,
        restore_point: None,
    };
    let (id, path) = save(&request.work, &request.instance_id, &change, None).unwrap();
    request.history_id = Some(id);
    path
}

/// Library tests only: stores a journal record for the device as `launch` does and returns the event file.
#[cfg(test)]
pub(super) fn save_test_record(work: &Path, device: &str, change: &DriverChange) -> PathBuf {
    save(work, device, change, None).unwrap().1
}

/// Sandbox tests only: the restore point the child recorded in the event.
#[cfg(test)]
pub(super) fn test_event_point(path: &Path) -> Option<RestorePoint> {
    read_event(path)?.restore_point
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
            instance_id: None,
            action: DriverAction::Update,
            outcome: RestoreOutcome::RestartRequired,
            previous_version: "1.0.0.0".into(),
            selected_version: "2.0.0.0".into(),
            time: OffsetDateTime::UNIX_EPOCH,
            pending: None,
            confirmed_at: None,
            restore_point: None,
        };
        assert!(
            list(tmp.path(), "ROOT\\DEVICE\\1", None)
                .unwrap()
                .is_empty()
        );
        let first_id = save(tmp.path(), "ROOT\\DEVICE\\1", &first, None).unwrap().0;
        let other_id = save(tmp.path(), "ROOT\\DEVICE\\2", &first, None).unwrap().0;
        let second = DriverChange {
            history_id: None,
            instance_id: None,
            action: DriverAction::Restore,
            outcome: RestoreOutcome::Applied,
            previous_version: first.selected_version.clone(),
            selected_version: first.previous_version.clone(),
            time: first.time + time::Duration::seconds(1),
            pending: None,
            confirmed_at: None,
            restore_point: None,
        };
        let second_id = save(tmp.path(), "ROOT\\DEVICE\\1", &second, None)
            .unwrap()
            .0;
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
    fn recent_history_checks_device_identity_and_leaves_existing_records_untouched() {
        let work = tempfile::tempdir().unwrap();
        let known_id = r"ROOT\KNOWN";
        let new_id = r"ROOT\NEW";
        let root = work.path().join("history");
        let known = [known_id.into()];
        assert!(list_recent(work.path(), &known).unwrap().is_empty());
        assert!(!root.exists());

        let legacy = serde_json::json!({
            "action": "update", "outcome": "restart_required",
            "previousVersion": "1.0", "selectedVersion": "2.0",
            "time": "2026-01-01T00:00:00Z",
            "historyId": "FFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFF",
            "pending": {
                "previousInf": "C:\\Private\\old.inf",
                "expected": { "kind": "system_rollback" }
            }
        });
        let mut change: DriverChange = serde_json::from_value(legacy.clone()).unwrap();
        let known_event_id = "000000000000000000000000000000AB";
        let (_, legacy_path) = save(work.path(), known_id, &change, Some(known_event_id)).unwrap();
        let unknown_event_id = save(work.path(), r"ROOT\UNKNOWN", &change, None).unwrap().0;
        let legacy_bytes = serde_json::to_vec(&legacy).unwrap();
        fs::write(&legacy_path, &legacy_bytes).unwrap();
        change.instance_id = Some(new_id.to_ascii_lowercase());
        let new_event_id = save(work.path(), new_id, &change, None).unwrap().0;
        let mismatch_event_id = save(work.path(), known_id, &change, None).unwrap().0;

        let directory = history_key(&root, known_id);
        let mut oversized = serde_json::to_vec(&change).unwrap();
        oversized.resize(MAX_EVENT_BYTES as usize + 1, b' ');
        fs::write(
            directory.join(format!("event-{}.json", "0".repeat(32))),
            oversized,
        )
        .unwrap();
        let bytes = serde_json::to_vec(&change).unwrap();
        fs::write(directory.join("event-invalid.json"), &bytes).unwrap();
        fs::create_dir(root.join("not-a-hash")).unwrap();
        fs::write(
            root.join("not-a-hash")
                .join(format!("event-{known_event_id}.json")),
            &bytes,
        )
        .unwrap();

        let entries = list_recent(work.path(), &known).unwrap();
        assert_eq!(entries.len(), 4);
        let identity_by_event: HashMap<_, _> = entries
            .iter()
            .map(|entry| {
                (
                    entry.history_id.as_deref().unwrap(),
                    entry.instance_id.as_deref(),
                )
            })
            .collect();
        assert_eq!(identity_by_event[known_event_id], Some(known_id));
        assert_eq!(identity_by_event[unknown_event_id.as_str()], None);
        assert_eq!(identity_by_event[new_event_id.as_str()], Some(r"root\new"));
        assert_eq!(identity_by_event[mismatch_event_id.as_str()], None);
        assert!(entries.iter().all(
            |entry| entry.outcome == RestoreOutcome::RestartRequired && entry.pending.is_none()
        ));
        assert_eq!(fs::read(legacy_path).unwrap(), legacy_bytes);
    }

    #[test]
    fn recent_history_keeps_only_the_newest_with_stable_ties() {
        let work = tempfile::tempdir().unwrap();
        let root = work.path().join("history");
        let mut directories = [history_key(&root, "FIRST"), history_key(&root, "SECOND")];
        directories.sort();
        for directory in &directories {
            fs::create_dir_all(directory).unwrap();
        }
        let mut event = serde_json::json!({
            "action": "restore", "outcome": "applied",
            "previousVersion": "2.0", "selectedVersion": "1.0",
            "time": "2026-01-01T00:00:00Z"
        });
        for id in (0..400).rev() {
            fs::write(
                directories[id % 2].join(format!("event-{id:032x}.json")),
                event.to_string(),
            )
            .unwrap();
        }
        event["time"] = serde_json::json!("2026-01-02T00:00:00Z");
        fs::write(
            directories[1].join("event-FFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFF.json"),
            event.to_string(),
        )
        .unwrap();

        let entries = list_recent(work.path(), &[]).unwrap();
        assert_eq!(entries.len(), MAX_RECENT_EVENTS);
        assert_eq!(
            entries[0].history_id.as_deref(),
            Some("FFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFF")
        );
        for (index, entry) in entries[1..].iter().enumerate() {
            assert_eq!(
                entry.history_id.as_ref().unwrap(),
                &format!("{:032x}", index * 2)
            );
        }
    }

    fn record(
        action: DriverAction,
        outcome: RestoreOutcome,
        previous: &str,
        selected: &str,
    ) -> DriverChange {
        DriverChange {
            history_id: None,
            instance_id: None,
            action,
            outcome,
            previous_version: previous.into(),
            selected_version: selected.into(),
            time: OffsetDateTime::UNIX_EPOCH,
            pending: None,
            confirmed_at: None,
            restore_point: None,
        }
    }

    #[test]
    fn needed_versions_table() {
        use DriverAction::{Restore, Update};
        use RestoreOutcome::*;
        // The history is newest first.
        let needed =
            |history: Vec<DriverChange>, current: Option<&str>| needed_versions(&history, current);
        assert!(needed(vec![], Some("2.0.0.0")).is_empty());
        assert!(needed(vec![record(Update, Applied, "1.0.0.0", "2.0.0.0")], None).is_empty());
        let pending = || record(Update, RestartRequired, "1.0.0.0", "2.0.0.0");
        assert_eq!(needed(vec![pending()], Some("2.0.0.0")), ["1.0.0.0"]);
        assert_eq!(
            needed(
                vec![record(Update, Cancelled, "2.0.0.0", ""), pending()],
                Some("2.0.0.0")
            ),
            ["1.0.0.0"]
        );
        // Nothing older than the newest confirmed change counts.
        assert!(
            needed(
                vec![
                    record(Update, Unchanged, "2.0.0.0", ""),
                    record(Update, Applied, "2.0.0.0", "3.0.0.0"),
                    pending()
                ],
                Some("3.0.0.0")
            )
            .is_empty()
        );
        assert_eq!(
            needed(vec![record(Update, Partial, "1.0.0.0", "2.0.0.0")], None),
            ["1.0.0.0"]
        );
        assert_eq!(
            needed(vec![record(Update, Started, "1.0.0.0", "")], None),
            ["1.0.0.0"]
        );
        // A failed change that left the previous driver in place needs nothing; one that did not (or an absent device) does.
        let failed = || record(Update, Failed, "1.0.0.0", "2.0.0.0");
        assert_eq!(
            needed(vec![failed(), pending()], Some("1.0.0.0")),
            ["1.0.0.0"]
        );
        assert!(needed(vec![failed()], Some("1.00.0.0")).is_empty());
        assert_eq!(needed(vec![failed()], Some("2.0.0.0")), ["1.0.0.0"]);
        assert_eq!(needed(vec![failed()], None), ["1.0.0.0"]);
        assert!(
            needed(
                vec![
                    record(Update, NoBackup, "1.0.0.0", ""),
                    failed(),
                    record(Update, Applied, "1.0.0.0", "2.0.0.0")
                ],
                Some("1.0.0.0")
            )
            .is_empty()
        );
        // A restore keeps both its source and its target.
        assert_eq!(
            needed(
                vec![record(Restore, Partial, "2.0.0.0", "1.0.0.0")],
                Some("1.0.0.0")
            ),
            ["2.0.0.0", "1.0.0.0"]
        );
        // Several unconfirmed records all count.
        assert_eq!(
            needed(
                vec![record(Update, Partial, "2.0.0.0", "3.0.0.0"), pending()],
                Some("3.0.0.0")
            ),
            ["2.0.0.0", "1.0.0.0"]
        );
        // Old records keep a full INF path in `pending`; the match never looks at it.
        let mut legacy = pending();
        legacy.pending = Some(PendingDriver {
            previous_inf: r"C:\Private\old.inf".into(),
            expected: ExpectedDriver::SystemRollback,
            boot: None,
        });
        assert_eq!(needed(vec![legacy], Some("2.0.0.0")), ["1.0.0.0"]);
        assert!(same_version("1.0.0.0", "1.00.0.0"));
        assert!(same_version("1.0", "1.0"));
        assert!(!same_version("1.0", "1.00"));
    }

    #[test]
    fn needed_versions_now_refuses_unreadable_records() {
        let work = tempfile::tempdir().unwrap();
        let device = r"ROOT\DEVICE\7";
        assert!(
            needed_versions_now(work.path(), device, None)
                .unwrap()
                .is_empty()
        );
        let change = record(
            DriverAction::Update,
            RestoreOutcome::RestartRequired,
            "1.0.0.0",
            "2.0.0.0",
        );
        save(work.path(), device, &change, None).unwrap();
        let directory = history_key(&work.path().join("history"), device);
        fs::write(directory.join(".pending-temp"), b"not an event").unwrap();
        fs::write(directory.join("event-notanid.json"), b"not an event").unwrap();
        assert_eq!(
            needed_versions_now(work.path(), device, Some("2.0.0.0")).unwrap(),
            ["1.0.0.0"]
        );
        let unknown = directory.join(format!("event-{}.json", "a".repeat(32)));
        fs::write(
            &unknown,
            br#"{"action":"update","outcome":"from_the_future","previousVersion":"1.0.0.0","selectedVersion":"","time":"2026-01-01T00:00:00Z"}"#,
        )
        .unwrap();
        assert!(needed_versions_now(work.path(), device, None).is_err());
        let mut oversized = serde_json::to_vec(&change).unwrap();
        oversized.resize(MAX_EVENT_BYTES as usize + 1, b' ');
        fs::write(&unknown, oversized).unwrap();
        assert!(needed_versions_now(work.path(), device, None).is_err());
        fs::remove_file(&unknown).unwrap();
        assert_eq!(
            needed_versions_now(work.path(), device, None).unwrap(),
            ["1.0.0.0"]
        );
        // The plain re-read reports a history path that is not a folder.
        let other = tempfile::tempdir().unwrap();
        fs::write(other.path().join("history"), b"file").unwrap();
        assert!(needed_versions_now(other.path(), device, None).is_err());
    }

    #[test]
    fn pending_change_requires_a_newer_boot() {
        assert!(!different_boot(Some("boot-a"), Some("boot-a")));
        assert!(different_boot(Some("boot-a"), Some("boot-b")));
        assert!(!different_boot(None, Some("boot-b")));
        assert!(!different_boot(Some("boot-a"), None));
    }

    #[test]
    fn history_list_reports_an_invalid_history_directory() {
        let work = tempfile::tempdir().unwrap();
        fs::write(work.path().join("history"), b"not a directory").unwrap();
        assert!(list(work.path(), r"ROOT\FIXTURE", None).is_err());
    }

    #[test]
    fn history_stays_pending_until_confirmation_can_be_saved() {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_SHARE_READ;

        let work = tempfile::tempdir().unwrap();
        let instance_id = r"ROOT\FIXTURE";
        let change = DriverChange {
            history_id: None,
            instance_id: Some(instance_id.into()),
            action: DriverAction::SystemRollback,
            outcome: RestoreOutcome::RestartRequired,
            previous_version: "2.0.0.0".into(),
            selected_version: String::new(),
            time: OffsetDateTime::UNIX_EPOCH,
            pending: Some(PendingDriver {
                previous_inf: "oem2.inf".into(),
                expected: ExpectedDriver::SystemRollback,
                boot: Some("before".into()),
            }),
            confirmed_at: None,
            restore_point: None,
        };
        let snapshot = InventorySnapshot {
            captured_at: change.time + time::Duration::seconds(1),
            computer: crate::inventory::ComputerProfile {
                manufacturer: None,
                model: None,
                system_sku: None,
                windows_version: String::new(),
                architecture: String::new(),
            },
            devices: vec![Device {
                instance_id: instance_id.into(),
                name: String::new(),
                class_name: String::new(),
                class_guid: String::new(),
                manufacturer: None,
                driver_provider: None,
                driver_version: Some("1.0.0.0".into()),
                driver_date: None,
                driver_inf_path: Some("oem1.inf".into()),
                hardware_ids: Vec::new(),
                compatible_ids: Vec::new(),
                is_present: true,
                problem_code: Some(0),
                parent_instance_id: None,
                service: None,
                matching_device_id: None,
            }],
        };
        let boot = OnceCell::from(Some("after".into()));
        let (id, path) = save(work.path(), instance_id, &change, None).unwrap();
        let original = fs::read(&path).unwrap();
        let lock = fs::OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ)
            .open(&path)
            .unwrap();
        let pending = list_with_boot(work.path(), instance_id, Some(&snapshot), &boot).unwrap();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].history_id.as_deref(), Some(id.as_str()));
        assert_eq!(pending[0].outcome, RestoreOutcome::RestartRequired);
        assert!(pending[0].pending.is_some());
        assert!(pending[0].confirmed_at.is_none());
        assert_eq!(fs::read(&path).unwrap(), original);
        drop(lock);

        let applied = list_with_boot(work.path(), instance_id, Some(&snapshot), &boot).unwrap();
        assert_eq!(applied.len(), 1);
        assert_eq!(applied[0].history_id.as_deref(), Some(id.as_str()));
        assert_eq!(applied[0].outcome, RestoreOutcome::Applied);
        assert!(applied[0].pending.is_none());
        assert_eq!(applied[0].confirmed_at, Some(snapshot.captured_at));
        let saved = list(work.path(), instance_id, None).unwrap();
        assert_eq!(saved[0].history_id.as_deref(), Some(id.as_str()));
        assert_eq!(saved[0].instance_id.as_deref(), Some(instance_id));
        assert_eq!(saved[0].outcome, RestoreOutcome::Applied);
    }

    #[test]
    fn rejected_request_closes_the_same_operation_with_a_diagnostic() {
        let work = tempfile::tempdir().unwrap();
        let instance_id = r"ROOT\FIXTURE";
        let id = "0123456789abcdef0123456789abcdef";
        let request = RestoreRequest {
            work: work.path().to_owned(),
            instance_id: instance_id.into(),
            current_inf: "invalid".into(),
            current_version: "1.0.0.0".into(),
            history_id: None,
            restore_point: false,
            action: super::super::restore_process::DriverRequest::SystemRollback,
        };
        let result = launch(
            request,
            DriverAction::SystemRollback,
            None,
            Some(ExpectedDriver::SystemRollback),
            Some(id),
        );
        assert_eq!(
            result.err().as_deref(),
            Some("Некорректный запрос на восстановление драйвера.")
        );
        let entries = list(work.path(), instance_id, None).unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].history_id.as_deref(), Some(id));
        assert_eq!(entries[0].instance_id.as_deref(), Some(instance_id));
        assert_eq!(entries[0].outcome, RestoreOutcome::Failed);
        assert!(entries[0].pending.is_none());
    }

    #[test]
    fn restore_point_is_kept_and_a_bad_one_never_drops_the_event() {
        use super::super::restore_point::PointOutcome;
        let work = tempfile::tempdir().unwrap();
        let instance_id = r"ROOT\FIXTURE";
        let mut request = RestoreRequest {
            work: work.path().to_owned(),
            instance_id: instance_id.into(),
            current_inf: "oem1.inf".into(),
            current_version: "1.0.0.0".into(),
            history_id: None,
            restore_point: true,
            action: super::super::restore_process::DriverRequest::SystemRollback,
        };
        let path = begin_test_event(&mut request, DriverAction::Update);
        assert!(test_event_point(&path).is_none());
        let point = RestorePoint {
            outcome: PointOutcome::Created,
            sequence: Some(7),
            code: None,
            com_code: None,
        };
        record_result(&request, RestoreOutcome::Applied, Some(&point)).unwrap();
        let entries = list(work.path(), instance_id, None).unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].outcome, RestoreOutcome::Applied);
        assert_eq!(entries[0].restore_point.as_ref(), Some(&point));
        assert_eq!(test_event_point(&path), Some(point));
        assert!(
            serde_json::to_string(&entries[0])
                .unwrap()
                .contains(r#""restorePoint":{"outcome":"created","sequence":7}"#)
        );

        let mut event = serde_json::json!({
            "action": "update", "outcome": "applied",
            "previousVersion": "1.0", "selectedVersion": "2.0",
            "time": "2026-01-01T00:00:00Z",
        });
        let directory = history_key(&work.path().join("history"), instance_id);
        let write = |name: &str, point: serde_json::Value, event: &mut serde_json::Value| {
            event["restorePoint"] = point;
            fs::write(directory.join(name), event.to_string()).unwrap();
        };
        let bad = "00000000000000000000000000000001";
        let future = "00000000000000000000000000000002";
        write(
            &format!("event-{bad}.json"),
            serde_json::json!({ "outcome": "created", "sequence": "x" }),
            &mut event,
        );
        write(
            &format!("event-{future}.json"),
            serde_json::json!({ "outcome": "future_value" }),
            &mut event,
        );
        let entries = list(work.path(), instance_id, None).unwrap();
        assert_eq!(entries.len(), 3);
        let by_id = |id: &str| {
            entries
                .iter()
                .find(|entry| entry.history_id.as_deref() == Some(id))
                .unwrap()
        };
        assert_eq!(by_id(bad).restore_point, None);
        assert_eq!(
            by_id(future)
                .restore_point
                .as_ref()
                .map(|point| point.outcome),
            Some(PointOutcome::Unknown)
        );
    }

    #[test]
    fn rollback_helper_preserves_the_original_record_and_boot() {
        let work = tempfile::tempdir().unwrap();
        let request = RestoreRequest {
            work: work.path().to_owned(),
            instance_id: "ROOT\\FIXTURE".into(),
            current_inf: "oem1.inf".into(),
            current_version: "1.0.0.0".into(),
            history_id: Some("0123456789abcdef0123456789abcdef".into()),
            restore_point: false,
            action: super::super::restore_process::DriverRequest::SystemRollback,
        };
        let change = DriverChange {
            history_id: None,
            instance_id: Some(request.instance_id.clone()),
            action: DriverAction::SystemRollback,
            outcome: RestoreOutcome::Started,
            previous_version: request.current_version.clone(),
            selected_version: String::new(),
            time: OffsetDateTime::UNIX_EPOCH,
            pending: Some(PendingDriver {
                previous_inf: request.current_inf.clone(),
                expected: ExpectedDriver::SystemRollback,
                boot: Some("fixture-boot".into()),
            }),
            confirmed_at: None,
            restore_point: None,
        };
        let (_, path) = save(
            work.path(),
            &request.instance_id,
            &change,
            request.history_id.as_deref(),
        )
        .unwrap();
        let started = fs::read(&path).unwrap();
        let result = resolve_launch(
            &request,
            Err(RestoreLaunchError::OutcomeUnknown("fixture error".into())),
        );
        assert_eq!(result, Err("fixture error".into()));
        assert_eq!(fs::read(path).unwrap(), started);
        assert!(
            save(
                work.path(),
                &request.instance_id,
                &change,
                request.history_id.as_deref()
            )
            .is_err()
        );
        record_result(&request, RestoreOutcome::RestartRequired, None).unwrap();
        let entries = list(work.path(), &request.instance_id, None).unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].history_id, request.history_id);
        assert_eq!(
            entries[0].instance_id.as_deref(),
            Some(request.instance_id.as_str())
        );
        assert_eq!(entries[0].outcome, RestoreOutcome::RestartRequired);
        assert_eq!(
            entries[0].pending.as_ref().unwrap().boot.as_deref(),
            Some("fixture-boot")
        );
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
            reconcile_all(work, &snapshot);
            let mut matching = list(work, &saved.0, None)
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
                instance_id: Some(device.instance_id.clone()),
                action: DriverAction::Restore,
                outcome: RestoreOutcome::RestartRequired,
                previous_version: String::new(),
                selected_version: version.to_owned(),
                time: OffsetDateTime::now_utc(),
                pending: Some(PendingDriver {
                    previous_inf: "previous-fixture.inf".into(),
                    boot: Some(boot_id().expect("Windows startup event")),
                    expected: ExpectedDriver::Inbox {
                        inf: inf.to_owned(),
                        anchor,
                    },
                }),
                confirmed_at: None,
                restore_point: None,
            };
            fs::create_dir(work).unwrap();
            let id = save(work, &device.instance_id, &change, None).unwrap().0;
            let cancelled = DriverChange {
                time: change.time + time::Duration::seconds(1),
                pending: None,
                outcome: RestoreOutcome::Cancelled,
                ..change
            };
            save(work, &device.instance_id, &cancelled, None).unwrap();
            let fresh = crate::inventory::scan().unwrap();
            let entries = list(work, &device.instance_id, Some(&fresh)).unwrap();
            assert_eq!(entries[0].outcome, RestoreOutcome::Cancelled);
            assert_eq!(entries[1].outcome, RestoreOutcome::RestartRequired);
            assert!(entries[1].confirmed_at.is_none());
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
