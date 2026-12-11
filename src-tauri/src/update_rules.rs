use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fs;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use time::{Duration, OffsetDateTime};

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum RuleAction {
    Hide,
    Snooze,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct UpdateRule {
    key: String,
    title: String,
    #[serde(default, with = "time::serde::rfc3339::option")]
    until: Option<OffsetDateTime>,
}

impl UpdateRule {
    fn active(&self, now: OffsetDateTime) -> bool {
        self.until.is_none_or(|until| until > now)
    }
}

pub(crate) fn validate_key(key: &str) -> Result<(), String> {
    if key.split_once(':').is_some_and(|(id, revision)| {
        crate::updates::valid_update_id(id)
            && revision
                .parse::<u32>()
                .is_ok_and(|value| value.to_string() == revision)
    }) {
        Ok(())
    } else {
        Err("Некорректный идентификатор обновления.".into())
    }
}

fn path(root: &Path, key: &str) -> PathBuf {
    root.join(format!("{}.json", hex::encode(Sha256::digest(key))))
}

fn root(work: &Path) -> Result<Option<PathBuf>, String> {
    let directory = work.join("update-rules");
    match crate::packages::checked_metadata(&directory)? {
        Some(info) if info.is_dir() => Ok(Some(directory)),
        Some(_) => Err("Путь правил обновления не является папкой.".into()),
        None => Ok(None),
    }
}

fn read(file: &Path) -> Result<Option<UpdateRule>, String> {
    let Some(metadata) = crate::packages::checked_metadata(file)? else {
        return Ok(None);
    };
    if !metadata.is_file() || metadata.len() > 32768 {
        return Err("Файл правила обновления повреждён.".into());
    }
    let input = fs::File::open(file).map_err(error)?;
    serde_json::from_reader(input.take(32768))
        .map(Some)
        .map_err(error)
}

pub(crate) fn is_hidden(work: &Path, key: &str) -> Result<bool, String> {
    validate_key(key)?;
    let Some(root) = root(work)? else {
        return Ok(false);
    };
    Ok(read(&path(&root, key))?
        .is_some_and(|rule| rule.key == key && rule.active(OffsetDateTime::now_utc())))
}

pub(crate) fn list(work: &Path) -> Result<Vec<UpdateRule>, String> {
    let Some(root) = root(work)? else {
        return Ok(Vec::new());
    };
    let mut rules = Vec::new();
    let now = OffsetDateTime::now_utc();
    for entry in fs::read_dir(&root).map_err(error)? {
        let file = entry.map_err(error)?.path();
        if file.extension().and_then(|extension| extension.to_str()) != Some("json") {
            continue;
        }
        if let Ok(Some(rule)) = read(&file)
            && validate_key(&rule.key).is_ok()
            && path(&root, &rule.key) == file
            && rule.active(now)
        {
            rules.push(rule);
        }
    }
    rules.sort_by(|left, right| left.title.cmp(&right.title).then(left.key.cmp(&right.key)));
    Ok(rules)
}

pub(crate) fn set(
    work: &Path,
    key: String,
    title: String,
    action: RuleAction,
) -> Result<UpdateRule, String> {
    validate_key(&key)?;
    let root = crate::packages::work_directory(&work.join("update-rules"))?;
    let target = path(&root, &key);
    crate::packages::checked_metadata(&target)?;
    let until = match action {
        RuleAction::Hide => None,
        RuleAction::Snooze => Some(OffsetDateTime::now_utc() + Duration::days(7)),
    };
    let title = title.chars().take(500).collect();
    let rule = UpdateRule { key, title, until };
    let mut temp = tempfile::NamedTempFile::new_in(root).map_err(error)?;
    serde_json::to_writer(&mut temp, &rule).map_err(error)?;
    temp.flush().map_err(error)?;
    temp.as_file().sync_all().map_err(error)?;
    temp.persist(target).map_err(error)?;
    Ok(rule)
}

pub(crate) fn clear(work: &Path, key: &str) -> Result<(), String> {
    validate_key(key)?;
    let Some(root) = root(work)? else {
        return Ok(());
    };
    let file = path(&root, key);
    if !crate::packages::checked_metadata(&file)?.is_some_and(|metadata| metadata.is_file()) {
        return Ok(());
    }
    match fs::remove_file(file) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(failure) => Err(error(failure)),
    }
}

fn error(error: impl std::fmt::Display) -> String {
    format!("Не удалось сохранить или прочитать правило обновления ({error}).")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rules_apply_to_one_revision_and_can_be_removed() {
        let work = tempfile::tempdir().unwrap();
        let selected = "ca1950c6-f57b-4c6d-ae0e-cd6d00769021:3";
        let next = "ca1950c6-f57b-4c6d-ae0e-cd6d00769021:4";
        set(
            work.path(),
            selected.into(),
            "Driver".into(),
            RuleAction::Hide,
        )
        .unwrap();
        assert!(is_hidden(work.path(), selected).unwrap());
        assert!(!is_hidden(work.path(), next).unwrap());

        let snoozed = set(
            work.path(),
            selected.into(),
            "Driver".into(),
            RuleAction::Snooze,
        )
        .unwrap();
        assert!(snoozed.until.is_some());
        assert!(!snoozed.active(OffsetDateTime::now_utc() + Duration::days(8)));
        assert_eq!(list(work.path()).unwrap().len(), 1);
        clear(work.path(), selected).unwrap();
        assert!(!is_hidden(work.path(), selected).unwrap());
    }
}
