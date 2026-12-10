use super::{MAX_PACKAGE, REPARSE_POINT, error, read_digest};
use serde::{Deserialize, Serialize};
use std::fs::{File, OpenOptions};
use std::io::{BufReader, Read, Seek, SeekFrom, Write};
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use windows_sys::Win32::Storage::FileSystem::{FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ};
use zip::{CompressionMethod, ZipArchive, ZipWriter, write::SimpleFileOptions};

const MANIFEST: &str = ".driver-updater-offline.json";
const VERSION: u32 = 1;
pub(crate) const MIN_ENTRIES: usize = 2;
pub(crate) const MAX_ENTRIES: usize = 16;
pub(crate) const MAX_TOTAL: u64 = 2 * 1024 * 1024 * 1024;
const NAME_LIMIT: usize = 1024;
const MANIFEST_LIMIT: u64 = 64 * 1024;
const ARCHIVE_LIMIT: u64 = MAX_TOTAL + MANIFEST_LIMIT + 4096;
const INVALID_ARCHIVE: &str = "Некорректная структура ZIP офлайн-набора.";

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Manifest {
    schema_version: u32,
    drivers: Vec<Driver>,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Driver {
    name: String,
    size: u64,
    sha256: String,
}

pub(crate) fn display_name(inf: &str, version: Option<&str>, provider: Option<&str>) -> String {
    let mut name = inf.to_owned();
    for metadata in [version, provider].into_iter().flatten().map(str::trim) {
        if metadata.is_empty() {
            continue;
        }
        let candidate = format!("{name} — {metadata}");
        if check_name(&candidate).is_ok() {
            name = candidate;
        }
    }
    name
}

pub(crate) fn write(destination: &Path, entries: &[(String, PathBuf)]) -> Result<(), String> {
    check_count(entries.len())?;
    for (name, _) in entries {
        check_name(name)?;
    }
    let parent = destination
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let mut temporary = tempfile::NamedTempFile::new_in(parent).map_err(error)?;
    let mut archive = ZipWriter::new(temporary.as_file_mut());
    let options = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
    let mut drivers = Vec::with_capacity(entries.len());
    let mut remaining = MAX_TOTAL;
    let cancel = AtomicBool::new(false);
    for (index, (name, path)) in entries.iter().enumerate() {
        let mut input = open_regular(path)?;
        let size = input.metadata().map_err(error)?.len();
        if size == 0 || size > remaining.min(MAX_PACKAGE) {
            return Err(
                "Превышен допустимый размер архива драйвера или всего офлайн-набора.".into(),
            );
        }
        archive
            .start_file(bundle_name(index), options)
            .map_err(error)?;
        let (sha256, copied) = read_digest(&mut input, Some(&mut archive), size, &cancel)?;
        if copied != size {
            return Err("Архив драйвера изменился при сохранении офлайн-набора.".into());
        }
        remaining -= copied;
        drivers.push(Driver {
            name: name.clone(),
            size,
            sha256,
        });
    }
    let manifest = Manifest {
        schema_version: VERSION,
        drivers,
    };
    let encoded = serde_json::to_vec(&manifest).map_err(error)?;
    if encoded.len() as u64 > MANIFEST_LIMIT {
        return Err("Манифест офлайн-набора превышает допустимый размер.".into());
    }
    archive.start_file(MANIFEST, options).map_err(error)?;
    archive.write_all(&encoded).map_err(error)?;
    archive.finish().map_err(error)?;
    temporary.as_file().sync_all().map_err(error)?;
    temporary.persist(destination).map_err(error)?;
    Ok(())
}

pub(crate) fn read(source: &Path, directory: &Path) -> Result<Vec<(String, PathBuf)>, String> {
    let mut input = BufReader::new(open_regular(source)?);
    let count = check_layout(&mut input)?;
    let mut archive = ZipArchive::new(input).map_err(error)?;
    if archive.len() != count + 1 || archive.has_duplicate_names() {
        return Err(INVALID_ARCHIVE.into());
    }
    let mut encoded = Vec::new();
    archive
        .by_index(count)
        .map_err(error)?
        .take(MANIFEST_LIMIT + 1)
        .read_to_end(&mut encoded)
        .map_err(error)?;
    if encoded.len() as u64 > MANIFEST_LIMIT {
        return Err("Манифест офлайн-набора превышает допустимый размер.".into());
    }
    let manifest: Manifest = serde_json::from_slice(&encoded).map_err(error)?;
    if manifest.schema_version != VERSION {
        return Err("Эта версия манифеста офлайн-набора не поддерживается.".into());
    }
    if manifest.drivers.len() != count {
        return Err("Число драйверов не совпадает с манифестом офлайн-набора.".into());
    }
    for (index, driver) in manifest.drivers.iter().enumerate() {
        check_name(&driver.name)?;
        if driver.size != archive.metadata().entry(index).map_err(error)?.size()
            || driver.sha256.len() != 64
            || !driver.sha256.bytes().all(|byte| byte.is_ascii_hexdigit())
        {
            return Err("Некорректный размер или SHA-256 в манифесте офлайн-набора.".into());
        }
    }

    let staging = tempfile::tempdir_in(directory).map_err(error)?;
    let cancel = AtomicBool::new(false);
    let mut result = Vec::with_capacity(count);
    for (index, driver) in manifest.drivers.into_iter().enumerate() {
        let path = staging.path().join(bundle_name(index));
        let mut output = File::create_new(&path).map_err(error)?;
        let mut member = archive.by_index(index).map_err(error)?;
        let (sha256, size) = read_digest(&mut member, Some(&mut output), driver.size, &cancel)?;
        if size != driver.size || !sha256.eq_ignore_ascii_case(&driver.sha256) {
            return Err("Содержимое архива драйвера не совпадает с SHA-256 офлайн-набора.".into());
        }
        result.push((driver.name, path));
    }
    // The caller's TempDir owns the verified files from this point on.
    let _ = staging.keep();
    Ok(result)
}

fn bundle_name(index: usize) -> String {
    format!("driver-{:02}.zip", index + 1)
}

fn check_count(count: usize) -> Result<(), String> {
    if !(MIN_ENTRIES..=MAX_ENTRIES).contains(&count) {
        return Err(format!(
            "Офлайн-набор должен содержать от {MIN_ENTRIES} до {MAX_ENTRIES} драйверов."
        ));
    }
    Ok(())
}

fn check_name(name: &str) -> Result<(), String> {
    if name.trim().is_empty() || name.len() > NAME_LIMIT || name.chars().any(char::is_control) {
        return Err("Некорректное отображаемое имя драйвера в офлайн-наборе.".into());
    }
    Ok(())
}

fn open_regular(path: &Path) -> Result<File, String> {
    let input = OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
        .map_err(error)?;
    let metadata = input.metadata().map_err(error)?;
    if !metadata.is_file() || metadata.file_attributes() & REPARSE_POINT != 0 {
        return Err("Для офлайн-набора нужен обычный файл.".into());
    }
    Ok(input)
}

// V1 uses consecutive stored ZIP32 members and a regular central directory. Check
// both sets of headers before ZipArchive parses untrusted counts and extra fields.
fn check_layout(input: &mut BufReader<File>) -> Result<usize, String> {
    const END_SIZE: usize = 22;
    let length = input.get_ref().metadata().map_err(error)?.len();
    if !(END_SIZE as u64..=ARCHIVE_LIMIT).contains(&length) {
        return Err("Недопустимый размер файла офлайн-набора.".into());
    }
    let directory_end = length - END_SIZE as u64;
    let mut end = [0; END_SIZE];
    input.seek(SeekFrom::Start(directory_end)).map_err(error)?;
    input.read_exact(&mut end).map_err(error)?;
    let members = u16_at(&end, 10) as usize;
    let count = members.checked_sub(1).ok_or(INVALID_ARCHIVE)?;
    let directory_start = u64::from(u32_at(&end, 16));
    if &end[..4] != b"PK\x05\x06"
        || end[4..8] != [0; 4]
        || end[8..10] != end[10..12]
        || end[20..22] != [0; 2]
        || directory_start + u64::from(u32_at(&end, 12)) != directory_end
    {
        return Err(INVALID_ARCHIVE.into());
    }
    check_count(count)?;

    let mut directory_offset = directory_start;
    let mut member_offset = 0;
    let mut remaining = MAX_TOTAL;
    for index in 0..members {
        let bundle = bundle_name(index);
        let (name, limit) = if index == count {
            (MANIFEST, MANIFEST_LIMIT)
        } else {
            (bundle.as_str(), remaining.min(MAX_PACKAGE))
        };
        let mut central = [0; 46];
        let mut local = [0; 30];
        let name_len = name.len() as u64;
        let next_directory_offset = directory_offset + central.len() as u64 + name_len;
        if next_directory_offset > directory_end {
            return Err(INVALID_ARCHIVE.into());
        }
        input
            .seek(SeekFrom::Start(directory_offset))
            .map_err(error)?;
        input.read_exact(&mut central).map_err(error)?;
        let attributes = u32_at(&central, 38);
        let mode = (attributes >> 16) & 0xf000;
        let size = u64::from(u32_at(&central, 24));
        if &central[..4] != b"PK\x01\x02"
            || u16_at(&central, 8) & !0x800 != 0 // Only the UTF-8 flag is allowed.
            || central[10..12] != [0; 2] // Stored.
            || central[20..24] != central[24..28]
            || u16_at(&central, 28) as u64 != name_len
            || central[30..36] != [0; 6] // No extra field, comment or split disk.
            || attributes & (REPARSE_POINT | 0x10) != 0
            || !matches!(mode, 0 | 0x8000)
            || u64::from(u32_at(&central, 42)) != member_offset
            || !(1..=limit).contains(&size)
        {
            return Err(INVALID_ARCHIVE.into());
        }
        check_zip_name(input, name)?;

        let next_member_offset = member_offset + local.len() as u64 + name_len + size;
        if next_member_offset > directory_start {
            return Err(INVALID_ARCHIVE.into());
        }
        input.seek(SeekFrom::Start(member_offset)).map_err(error)?;
        input.read_exact(&mut local).map_err(error)?;
        if &local[..4] != b"PK\x03\x04"
            || local[6..26] != central[8..28]
            || u16_at(&local, 26) as u64 != name_len
            || local[28..30] != [0; 2]
        {
            return Err(INVALID_ARCHIVE.into());
        }
        check_zip_name(input, name)?;

        member_offset = next_member_offset;
        directory_offset = next_directory_offset;
        if index != count {
            remaining -= size;
        }
    }
    if member_offset != directory_start || directory_offset != directory_end {
        return Err(INVALID_ARCHIVE.into());
    }
    Ok(count)
}

fn check_zip_name(input: &mut impl Read, expected: &str) -> Result<(), String> {
    let mut name = [0; MANIFEST.len()];
    let bytes = &mut name[..expected.len()];
    input.read_exact(bytes).map_err(error)?;
    if bytes != expected.as_bytes() {
        return Err(INVALID_ARCHIVE.into());
    }
    Ok(())
}

fn u16_at(bytes: &[u8], offset: usize) -> u16 {
    u16::from_le_bytes(bytes[offset..][..2].try_into().unwrap())
}

fn u32_at(bytes: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes(bytes[offset..][..4].try_into().unwrap())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, io::Cursor};

    fn driver_zip(text: &str) -> Vec<u8> {
        let mut archive = ZipWriter::new(Cursor::new(Vec::new()));
        archive
            .start_file("driver/fixture.inf", SimpleFileOptions::default())
            .unwrap();
        archive.write_all(text.as_bytes()).unwrap();
        archive.finish().unwrap().into_inner()
    }

    #[test]
    fn offline_display_names_distinguish_drivers_and_skip_unusable_metadata() {
        let inf = "driver.inf";
        let name = display_name(inf, Some("1.2.3.4"), Some(" Поставщик "));
        assert_eq!(name, "driver.inf — 1.2.3.4 — Поставщик");
        assert_ne!(name, display_name(inf, Some("2.0.0.0"), Some("Поставщик")));
        assert_ne!(name, display_name(inf, Some("1.2.3.4"), Some("Другой")));
        assert_eq!(
            display_name(inf, None, Some("Поставщик")),
            "driver.inf — Поставщик"
        );
        assert_eq!(display_name(inf, Some(" \t"), Some("first\nsecond")), inf);

        let oversized = "я".repeat(NAME_LIMIT / 2);
        let name = display_name(inf, Some("1.2.3.4"), Some(&oversized));
        assert_eq!(name, "driver.inf — 1.2.3.4");
        assert!(check_name(&name).is_ok());
    }

    #[test]
    fn offline_set_round_trip_keeps_bundle_bytes_and_display_names() {
        let work = tempfile::tempdir().unwrap();
        let bundles = [driver_zip("first"), driver_zip("second")];
        let entries = ["../первый.inf", "второй.inf"].map(str::to_owned);
        let sources: Vec<_> = entries
            .iter()
            .zip(bundles.iter())
            .enumerate()
            .map(|(index, (name, bytes))| {
                let path = work.path().join(bundle_name(index));
                fs::write(&path, bytes).unwrap();
                (name.clone(), path)
            })
            .collect();
        let archive = work.path().join("offline.zip");
        write(&archive, &sources).unwrap();

        let import = tempfile::tempdir().unwrap();
        let extracted = read(&archive, import.path()).unwrap();
        assert_eq!(extracted.len(), bundles.len());
        for (index, ((name, path), bytes)) in extracted.into_iter().zip(bundles).enumerate() {
            assert_eq!(name, entries[index]);
            assert!(path.starts_with(import.path()));
            assert_eq!(
                path.file_name().unwrap().to_str().unwrap(),
                bundle_name(index)
            );
            assert_eq!(fs::read(path).unwrap(), bytes);
        }
    }

    #[test]
    fn offline_set_rejects_tampered_bundle_with_valid_zip_crc() {
        use sha2::{Digest, Sha256};

        let work = tempfile::tempdir().unwrap();
        let first = driver_zip("first");
        let second = driver_zip("second");
        let manifest = Manifest {
            schema_version: VERSION,
            drivers: [&first, &second]
                .into_iter()
                .map(|bytes| Driver {
                    name: "driver.inf".into(),
                    size: bytes.len() as u64,
                    sha256: hex::encode(Sha256::digest(bytes)),
                })
                .collect(),
        };
        let mut changed = second;
        changed[0] ^= 1;
        let path = work.path().join("tampered.zip");
        let mut archive = ZipWriter::new(File::create(&path).unwrap());
        let options = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
        for (index, bytes) in [first, changed].iter().enumerate() {
            archive.start_file(bundle_name(index), options).unwrap();
            archive.write_all(bytes).unwrap();
        }
        archive.start_file(MANIFEST, options).unwrap();
        serde_json::to_writer(&mut archive, &manifest).unwrap();
        drop(archive.finish().unwrap());

        let import = tempfile::tempdir().unwrap();
        assert!(read(&path, import.path()).unwrap_err().contains("SHA-256"));
        assert!(fs::read_dir(import.path()).unwrap().next().is_none());
    }

    #[test]
    fn offline_set_rejects_entries_outside_its_format() {
        let work = tempfile::tempdir().unwrap();
        let archive = work.path().join("offline.zip");
        let bundle = work.path().join("bundle.zip");
        fs::write(&bundle, driver_zip("first")).unwrap();
        write(
            &archive,
            &[
                ("one.inf".into(), bundle.clone()),
                ("two.inf".into(), bundle),
            ],
        )
        .unwrap();
        let valid = fs::read(&archive).unwrap();
        let directory = u32_at(&valid, valid.len() - 6) as usize;
        let second = directory + 46 + bundle_name(0).len();

        let mut traversal = valid.clone();
        traversal[30..43].copy_from_slice(b"../driver.zip");
        let mut duplicate = valid.clone();
        duplicate[second + 46..second + 59].copy_from_slice(bundle_name(0).as_bytes());
        let mut link = valid.clone();
        link[directory + 38..directory + 42].copy_from_slice(&(0xa000u32 << 16).to_le_bytes());
        let mut compressed = valid.clone();
        compressed[directory + 10] = 8;
        let mut trailing = valid;
        trailing.push(0);

        let import = tempfile::tempdir().unwrap();
        for bytes in [traversal, duplicate, link, compressed, trailing] {
            fs::write(&archive, bytes).unwrap();
            assert!(read(&archive, import.path()).is_err());
            assert!(fs::read_dir(import.path()).unwrap().next().is_none());
        }
    }

    #[test]
    fn failed_export_preserves_the_previous_offline_set() {
        let work = tempfile::tempdir().unwrap();
        let archive = work.path().join("offline.zip");
        let bundle = work.path().join("bundle.zip");
        fs::write(&bundle, driver_zip("first")).unwrap();
        write(
            &archive,
            &[
                ("one.inf".into(), bundle.clone()),
                ("two.inf".into(), bundle.clone()),
            ],
        )
        .unwrap();
        let previous = fs::read(&archive).unwrap();
        let missing = work.path().join("missing.zip");

        assert!(
            write(
                &archive,
                &[("one.inf".into(), bundle), ("two.inf".into(), missing)]
            )
            .is_err()
        );
        assert_eq!(fs::read(&archive).unwrap(), previous);
    }
}
