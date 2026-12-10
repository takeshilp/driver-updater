use super::{
    DriverReport, FileEvidence, MAX_DIRECT_PAYLOAD, MAX_ENTRIES, MAX_PACKAGE, checked_metadata,
    checked_relative, error, read_digest, regular_file_within,
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::Path;
use std::sync::atomic::AtomicBool;

pub(super) const MANIFEST: &str = ".driver-updater-bundle.json";
const PAYLOAD: &str = "driver";
const MANIFEST_LIMIT: u64 = 8 * 1024 * 1024;

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Manifest {
    schema_version: u32,
    inf: String,
    files: Vec<FileEvidence>,
}

pub(super) fn export(
    source: &Path,
    driver: &DriverReport,
    destination: &Path,
) -> Result<(), String> {
    verify_report(driver)?;
    if !super::extension(destination, "zip") {
        return Err("Для переноса выберите файл с расширением ZIP.".into());
    }
    let source_dir = source.parent().ok_or("Папка исходного INF недоступна.")?;
    let inf = source
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or("Некорректное имя INF.")?;
    let files = evidence(&driver.files)?;
    let inf_key = file_key(inf)?;
    if !files.contains_key(&inf_key)
        || files
            .keys()
            .any(|name| name.ends_with(".INF") && name != &inf_key)
    {
        return Err("Для переноса нужен ровно один проверенный INF.".into());
    }

    let parent = destination.parent().ok_or("Папка назначения недоступна.")?;
    let mut temporary = tempfile::NamedTempFile::new_in(parent).map_err(error)?;
    let mut archive = zip::ZipWriter::new(temporary.as_file_mut());
    let options = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated);
    let cancel = AtomicBool::new(false);
    let mut remaining = MAX_DIRECT_PAYLOAD;
    for file in &driver.files {
        let path = checked_relative(&file.path)?;
        if !regular_file_within(source_dir, &path)? {
            return Err("Проверенный файл пакета больше недоступен.".into());
        }
        let name = format!("{PAYLOAD}/{}", file.path.replace('\\', "/"));
        checked_relative(&name)?;
        archive.start_file(name, options).map_err(error)?;
        let mut input = File::open(source_dir.join(&path)).map_err(error)?;
        let (sha256, size) = read_digest(
            &mut input,
            Some(&mut archive),
            remaining.min(MAX_PACKAGE),
            &cancel,
        )?;
        if !sha256.eq_ignore_ascii_case(&file.sha256) {
            return Err("Файлы пакета изменились после проверки.".into());
        }
        remaining -= size;
    }
    let manifest = Manifest {
        schema_version: 1,
        inf: inf.to_owned(),
        files: driver
            .files
            .iter()
            .map(|file| FileEvidence {
                path: file.path.clone(),
                sha256: file.sha256.clone(),
            })
            .collect(),
    };
    let encoded = serde_json::to_vec(&manifest).map_err(error)?;
    if encoded.len() as u64 > MANIFEST_LIMIT {
        return Err("Манифест пакета превышает допустимый размер.".into());
    }
    archive.start_file(MANIFEST, options).map_err(error)?;
    archive.write_all(&encoded).map_err(error)?;
    archive.finish().map_err(error)?;
    if temporary.as_file().metadata().map_err(error)?.len() > MAX_PACKAGE {
        return Err("Архив превышает допустимый размер для импорта.".into());
    }
    temporary.as_file().sync_all().map_err(error)?;
    temporary.persist(destination).map_err(error)?;
    Ok(())
}

pub(super) fn validate(root: &Path, drivers: &[DriverReport]) -> Result<(), String> {
    let path = root.join(MANIFEST);
    let Some(metadata) = checked_metadata(&path)? else {
        return Ok(());
    };
    if !metadata.is_file() || metadata.len() > MANIFEST_LIMIT {
        return Err("Манифест переносимого пакета повреждён.".into());
    }
    let input = File::open(path).map_err(error)?;
    let manifest: Manifest = serde_json::from_reader(input.take(MANIFEST_LIMIT)).map_err(error)?;
    let inf = checked_relative(&manifest.inf)?;
    let [driver] = drivers else {
        return Err("Переносимый пакет должен содержать один INF.".into());
    };
    if manifest.schema_version != 1
        || inf.components().count() != 1
        || checked_relative(&driver.inf_path)? != Path::new(PAYLOAD).join(inf)
    {
        return Err("INF не соответствует манифесту переносимого пакета.".into());
    }
    verify_report(driver)?;
    let expected = evidence(&manifest.files)?;
    if expected != evidence(&driver.files)? {
        return Err("Файлы переносимого пакета не совпадают с манифестом.".into());
    }

    let mut found = 0;
    let payload = root.join(PAYLOAD);
    let mut directories = vec![root.to_owned()];
    while let Some(directory) = directories.pop() {
        for entry in fs::read_dir(directory).map_err(error)? {
            let path = entry.map_err(error)?.path();
            let metadata = checked_metadata(&path)?.ok_or("Файл пакета исчез.")?;
            if metadata.is_dir() {
                if !path.starts_with(&payload) {
                    return Err("В переносимом пакете есть посторонняя папка.".into());
                }
                directories.push(path);
            } else if path != root.join(MANIFEST) {
                let relative = path.strip_prefix(&payload).map_err(error)?;
                if !metadata.is_file()
                    || !expected.contains_key(&file_key(&relative.to_string_lossy())?)
                {
                    return Err("В переносимом пакете есть посторонний файл.".into());
                }
                found += 1;
            }
        }
    }
    if found != expected.len() {
        return Err("В переносимом пакете отсутствуют файлы из манифеста.".into());
    }
    Ok(())
}

fn verify_report(driver: &DriverReport) -> Result<(), String> {
    if !driver.files_verified
        || !driver.issues.is_empty()
        || driver.files.len() != driver.file_count + 1
        || driver.files.len() >= MAX_ENTRIES
    {
        return Err("Для переноса нужен пакет, полностью подтверждённый каталогом CAT.".into());
    }
    Ok(())
}

fn file_key(name: &str) -> Result<String, String> {
    checked_relative(name)?;
    Ok(name.replace('\\', "/").to_uppercase())
}

fn evidence(files: &[FileEvidence]) -> Result<BTreeMap<String, String>, String> {
    if files.is_empty() || files.len() >= MAX_ENTRIES {
        return Err("Некорректное число файлов переносимого пакета.".into());
    }
    let mut paths = BTreeMap::new();
    for file in files {
        if file.sha256.len() != 64
            || !file.sha256.bytes().all(|byte| byte.is_ascii_hexdigit())
            || paths
                .insert(file_key(&file.path)?, file.sha256.to_ascii_uppercase())
                .is_some()
        {
            return Err("Некорректные хеши или повторяющиеся пути переносимого пакета.".into());
        }
    }
    Ok(paths)
}

#[cfg(test)]
mod tests {
    use super::*;
    use sha2::{Digest, Sha256};

    #[test]
    fn bundle_matches_verified_contents_and_rejects_an_extra_file() {
        let work = tempfile::tempdir().unwrap();
        let source = work.path().join("source");
        fs::create_dir(&source).unwrap();
        let files = [("unit.inf", "inf"), ("unit.cat", "catalog")]
            .into_iter()
            .map(|(path, content)| {
                fs::write(source.join(path), content).unwrap();
                FileEvidence {
                    path: path.into(),
                    sha256: hex::encode_upper(Sha256::digest(content)),
                }
            })
            .collect();
        let mut driver = DriverReport {
            inf_path: "unit.inf".into(),
            catalog_name: Some("unit.cat".into()),
            driver_version: None,
            driver_provider: None,
            class_guid: None,
            files_verified: true,
            verified_files: 1,
            file_count: 1,
            issues: Vec::new(),
            files,
            candidates: Vec::new(),
        };
        let archive = work.path().join("unit.zip");
        export(&source.join("unit.inf"), &driver, &archive).unwrap();
        let imported = work.path().join("import");
        fs::create_dir(&imported).unwrap();
        super::super::archive::extract(&archive, &imported, &AtomicBool::new(false)).unwrap();
        driver.inf_path = format!("{PAYLOAD}\\unit.inf");
        validate(&imported, std::slice::from_ref(&driver)).unwrap();
        fs::write(imported.join(PAYLOAD).join("unverified.txt"), b"extra").unwrap();
        assert!(validate(&imported, &[driver]).is_err());
    }
}
