use super::restore_process::{RestoreOutcome, RestoreRequest};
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
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct DriverChange {
    action: DriverAction,
    outcome: RestoreOutcome,
    previous_version: String,
    selected_version: String,
    time: DateTime<Utc>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ChangeResult {
    outcome: RestoreOutcome,
    history_saved: bool,
}

pub(crate) fn launch(
    request: RestoreRequest,
    action: DriverAction,
    selected_version: String,
) -> Result<ChangeResult, String> {
    let work = request.work.clone();
    let device = request.instance_id.clone();
    let previous_version = request.current_version.clone();
    let outcome = request.launch()?;
    let change = DriverChange {
        action,
        outcome,
        previous_version,
        selected_version,
        time: Utc::now(),
    };
    let history_saved =
        matches!(outcome, RestoreOutcome::Cancelled) || save(&work, &device, &change).is_ok();
    Ok(ChangeResult {
        outcome,
        history_saved,
    })
}

fn history_key(root: &Path, device: &str) -> PathBuf {
    root.join(hex::encode(Sha256::digest(device.to_ascii_uppercase())))
}

fn save(work: &Path, device: &str, change: &DriverChange) -> Result<(), String> {
    let root = crate::packages::work_directory(&work.join("history"))?;
    let device_dir = crate::packages::work_directory(&history_key(&root, device))?;
    let mut temp = tempfile::Builder::new()
        .prefix(".pending-")
        .tempfile_in(&device_dir)
        .map_err(error)?;
    serde_json::to_writer(&mut temp, change).map_err(error)?;
    temp.flush().map_err(error)?;
    temp.as_file().sync_all().map_err(error)?;
    let suffix = temp
        .path()
        .file_name()
        .and_then(|name| name.to_str())
        .and_then(|name| name.strip_prefix(".pending-"))
        .ok_or("Неверное имя записи истории.")?;
    let target = device_dir.join(format!("event-{suffix}.json"));
    temp.persist_noclobber(target).map_err(error)?;
    Ok(())
}

pub(crate) fn list(work: &Path, device: &str) -> Result<Vec<DriverChange>, String> {
    let root = work.join("history");
    let device_dir = history_key(&root, device);
    for directory in [&root, &device_dir] {
        match crate::packages::checked_metadata(directory)? {
            Some(entry) if entry.is_dir() => {}
            None => return Ok(Vec::new()),
            Some(_) => return Err("Путь истории драйверов не является папкой.".into()),
        }
    }
    let mut entries: Vec<DriverChange> = Vec::new();
    for file in fs::read_dir(device_dir).map_err(error)? {
        let path = file.map_err(error)?.path();
        if !path
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.starts_with("event-") && name.ends_with(".json"))
        {
            continue;
        }
        if !crate::packages::checked_metadata(&path)
            .ok()
            .flatten()
            .is_some_and(|entry| entry.is_file() && entry.len() <= 8192)
        {
            continue;
        }
        let Ok(file) = fs::File::open(path) else {
            continue;
        };
        if let Ok(entry) = serde_json::from_reader(file.take(8192)) {
            entries.push(entry);
        }
    }
    entries.sort_by_key(|entry| std::cmp::Reverse(entry.time));
    Ok(entries)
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
            action: DriverAction::Update,
            outcome: RestoreOutcome::RestartRequired,
            previous_version: "1.0.0.0".into(),
            selected_version: "2.0.0.0".into(),
            time: DateTime::UNIX_EPOCH,
        };
        assert!(list(tmp.path(), "ROOT\\DEVICE\\1").unwrap().is_empty());
        save(tmp.path(), "ROOT\\DEVICE\\1", &first).unwrap();
        save(tmp.path(), "ROOT\\DEVICE\\2", &first).unwrap();
        let second = DriverChange {
            action: DriverAction::Restore,
            outcome: RestoreOutcome::Applied,
            previous_version: first.selected_version.clone(),
            selected_version: first.previous_version.clone(),
            time: first.time + chrono::Duration::seconds(1),
        };
        save(tmp.path(), "ROOT\\DEVICE\\1", &second).unwrap();
        let first_device = history_key(&tmp.path().join("history"), "ROOT\\DEVICE\\1");
        fs::write(first_device.join("event-broken.json"), b"bad").unwrap();
        fs::write(first_device.join(".pending-ignored"), b"bad").unwrap();
        let changes = list(tmp.path(), "root\\device\\1").unwrap();
        assert_eq!(changes.len(), 2);
        assert_eq!(changes[0].action, DriverAction::Restore);
        assert_eq!(changes[1].outcome, RestoreOutcome::RestartRequired);
        assert_eq!(list(tmp.path(), "ROOT\\DEVICE\\2").unwrap().len(), 1);
    }
}
