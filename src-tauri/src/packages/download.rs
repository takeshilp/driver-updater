use super::{
    MAX_PACKAGE, PackageReport, archive, check_cancel, checked_metadata, error,
    inspect_cancellable, work_directory,
};
use crate::inventory::InventorySnapshot;
use reqwest::blocking::{Client, Response};
use reqwest::header::{
    ACCEPT_ENCODING, CONTENT_ENCODING, CONTENT_RANGE, ETAG, IF_RANGE, LOCATION, RANGE,
};
use reqwest::{StatusCode, Url, redirect};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fs::{self, File, OpenOptions, TryLockError};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

const DOMAINS: &[&str] = &[
    "windowsupdate.com",
    "update.microsoft.com",
    "download.microsoft.com",
];
const VENDOR_HOSTS: &[&str] = &[
    "dl.dell.com",
    "downloads.dell.com",
    "download.lenovo.com",
    "download.lenovo.com.cn",
    "ftp.hp.com",
    "ftp.ext.hp.com",
    "dlcdnet.asus.com",
    "dlcdnets.asus.com",
];
const RETAINED_BYTES: u64 = MAX_PACKAGE;
const RETAINED_KEYS: usize = 7;
const RETAINED_AGE: Duration = Duration::from_secs(60 * 60);

#[derive(Serialize, Deserialize)]
struct Resume {
    resource: String,
    etag: String,
    total: Option<u64>,
}

pub(super) fn download_and_inspect(
    input: &str,
    work: &Path,
    snapshot: &InventorySnapshot,
    cancel: &AtomicBool,
) -> Result<PackageReport, String> {
    check_cancel(cancel)?;
    let mut url = Url::parse(input).map_err(error)?;
    url.set_fragment(None);
    if !official_https(&url) {
        return Err("Only approved official HTTPS package hosts are allowed".into());
    }

    let work = work_directory(work)?;
    let cache = work_directory(&work.join("downloads-v2"))?;
    let key = resource_key(&url);
    let part_path = cache.join(format!("{key}.part"));
    let metadata_path = cache.join(format!("{key}.resume"));
    let lock_path = cache.join("cache.lock");
    checked_metadata(&lock_path)?;
    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(lock_path)
        .map_err(error)?;
    loop {
        check_cancel(cancel)?;
        match lock.try_lock() {
            Ok(()) => break,
            Err(TryLockError::WouldBlock) => std::thread::sleep(Duration::from_millis(150)),
            Err(TryLockError::Error(err)) => return Err(error(err)),
        }
    }

    prune_cache(&cache, &key)?;
    let retain = windows_update_package(url.as_str()).is_some();
    let name = url
        .path_segments()
        .and_then(|mut segments| segments.next_back())
        .filter(|name| !name.is_empty());
    if retain {
        for kind in ["zip", "cab"] {
            let complete = cache.join(format!("{key}.{kind}"));
            if let Some(metadata) = checked_metadata(&complete)? {
                if fresh(&metadata) && metadata.len() <= MAX_PACKAGE {
                    if let Ok(mut report) = inspect_cancellable(&complete, &work, snapshot, cancel)
                        && verified(&report)
                    {
                        if let Some(name) = name {
                            report.name = name.to_owned();
                        }
                        return Ok(report);
                    }
                    check_cancel(cancel)?;
                }
                remove_metadata(&complete)?;
            }
        }
    }

    checked_metadata(&part_path)?;
    checked_metadata(&metadata_path)?;
    let mut part = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(&part_path)
        .map_err(error)?;
    let client = Client::builder()
        .redirect(redirect::Policy::none())
        .https_only(true)
        .connect_timeout(Duration::from_secs(15))
        .timeout(Duration::from_secs(45))
        .build()
        .map_err(error)?;
    fill(&client, &url, &mut part, &metadata_path, cancel)?;
    check_cancel(cancel)?;

    part.rewind().map_err(error)?;
    let mut prefix = [0; 4];
    if let Err(err) = part.read_exact(&mut prefix) {
        if err.kind() == std::io::ErrorKind::UnexpectedEof {
            reset(&mut part, &metadata_path)?;
            return Err("The package download is too short".into());
        }
        return Err(error(err));
    }
    let Some(kind) = archive::kind(&prefix) else {
        reset(&mut part, &metadata_path)?;
        return Err("The download is not a ZIP or CAB archive".into());
    };
    drop(part);
    let complete = cache.join(format!("{key}.{kind}"));
    checked_metadata(&complete)?;
    remove_metadata(&complete)?;
    remove_metadata(&metadata_path)?;
    fs::rename(part_path, &complete).map_err(error)?;

    let report = inspect_cancellable(&complete, &work, snapshot, cancel);
    if !retain || !report.as_ref().is_ok_and(verified) {
        remove_metadata(&complete)?;
    }
    let mut report = report?;
    if let Some(name) = name {
        report.name = name.to_owned();
    }
    Ok(report)
}

fn verified(report: &PackageReport) -> bool {
    report
        .drivers
        .iter()
        .any(|driver| driver.files_verified && driver.issues.is_empty())
}

fn fresh(metadata: &fs::Metadata) -> bool {
    metadata
        .modified()
        .ok()
        .and_then(|time| time.elapsed().ok())
        .is_some_and(|age| age < RETAINED_AGE)
}

fn prune_cache(cache: &Path, current: &str) -> Result<(), String> {
    let mut groups =
        std::collections::BTreeMap::<String, Vec<(std::path::PathBuf, fs::Metadata)>>::new();
    for entry in fs::read_dir(cache).map_err(error)? {
        let path = entry.map_err(error)?.path();
        let Some((key, extension)) = path
            .file_name()
            .and_then(|name| name.to_str())
            .and_then(|name| name.split_once('.'))
        else {
            continue;
        };
        if key.len() != 64
            || !key.bytes().all(|byte| byte.is_ascii_hexdigit())
            || !matches!(extension, "part" | "resume" | "zip" | "cab")
        {
            continue;
        }
        let Some(metadata) = checked_metadata(&path)? else {
            continue;
        };
        if !metadata.is_file() {
            return Err("Invalid driver download cache file".into());
        }
        if !fresh(&metadata) || metadata.len() > MAX_PACKAGE {
            remove_metadata(&path)?;
        } else if key != current {
            groups
                .entry(key.to_owned())
                .or_default()
                .push((path, metadata));
        }
    }
    let mut groups: Vec<_> = groups.into_values().collect();
    groups.sort_by_cached_key(|files| {
        std::cmp::Reverse(
            files
                .iter()
                .filter_map(|(_, metadata)| metadata.modified().ok())
                .max(),
        )
    });
    let mut retained = 0;
    for (index, files) in groups.into_iter().enumerate() {
        let bytes = files
            .iter()
            .map(|(_, metadata)| metadata.len())
            .sum::<u64>();
        if index < RETAINED_KEYS && bytes <= RETAINED_BYTES - retained {
            retained += bytes;
        } else {
            for (file, _) in files {
                remove_metadata(&file)?;
            }
        }
    }
    Ok(())
}

fn fill(
    client: &Client,
    original: &Url,
    part: &mut File,
    metadata_path: &Path,
    cancel: &AtomicBool,
) -> Result<(), String> {
    let mut offset = part.metadata().map_err(error)?.len();
    let mut resume = read_resume(metadata_path).filter(|saved| {
        offset > 0
            && offset <= MAX_PACKAGE
            && saved
                .total
                .is_none_or(|total| (offset..=MAX_PACKAGE).contains(&total))
    });
    if resume.is_none() {
        offset = 0;
    }

    loop {
        let (mut response, effective, ranged) =
            send(client, original, resume.as_ref(), offset, cancel)?;
        let etag = response
            .headers()
            .get(ETAG)
            .and_then(|v| v.to_str().ok())
            .filter(|v| strong_etag(v))
            .map(str::to_owned);
        let range = response
            .headers()
            .get(CONTENT_RANGE)
            .and_then(|v| v.to_str().ok());
        let status = response.status();
        let length = response.content_length();

        if ranged && status == StatusCode::RANGE_NOT_SATISFIABLE {
            let total = range
                .and_then(|value| value.strip_prefix("bytes */"))
                .and_then(|s| s.parse::<u64>().ok());
            if resume.as_ref().is_some_and(|saved| {
                total == Some(offset)
                    && saved.total.is_none_or(|total| total == offset)
                    && etag.as_ref() == Some(&saved.etag)
            }) {
                return Ok(());
            }
            reset(part, metadata_path)?;
            resume = None;
            offset = 0;
            continue;
        }
        if response
            .headers()
            .get_all(CONTENT_ENCODING)
            .iter()
            .any(|value| !value.as_bytes().eq_ignore_ascii_case(b"identity"))
        {
            return Err("The server returned an unsupported content encoding".into());
        }

        let total = if status == StatusCode::PARTIAL_CONTENT && ranged {
            let parsed = range.and_then(content_range).filter(|(start, end, total)| {
                *start == offset
                    && *total <= MAX_PACKAGE
                    && *total > offset
                    && *end == *total - 1
                    && length.is_none_or(|length| length == *total - offset)
                    && resume.as_ref().is_some_and(|saved| {
                        saved.total.is_none_or(|expected| expected == *total)
                            && etag.as_ref() == Some(&saved.etag)
                    })
            });
            if let Some((_, _, total)) = parsed {
                Some(total)
            } else {
                reset(part, metadata_path)?;
                resume = None;
                offset = 0;
                continue;
            }
        } else if status == StatusCode::OK && !response.headers().contains_key(CONTENT_RANGE) {
            if length.is_some_and(|length| length == 0 || length > MAX_PACKAGE) {
                return Err("The download exceeds its allowed size or is empty".into());
            }
            reset(part, metadata_path)?;
            offset = 0;
            length
        } else {
            return Err(format!("Package server returned HTTP {status}"));
        };

        if let Some(etag) = etag {
            let saved = Resume {
                resource: resource_key(&effective),
                etag,
                total,
            };
            write_resume(metadata_path, &saved)?;
        }
        part.seek(SeekFrom::Start(offset)).map_err(error)?;
        let limit = total.unwrap_or(MAX_PACKAGE);
        let mut transferred = offset;
        let mut buffer = vec![0u8; 128 * 1024];
        loop {
            check_cancel(cancel)?;
            let read = response.read(&mut buffer);
            check_cancel(cancel)?;
            let read = read.map_err(error)?;
            if read == 0 {
                break;
            }
            if read as u64 > limit - transferred {
                reset(part, metadata_path)?;
                return Err("The download exceeds its declared or allowed size".into());
            }
            part.write_all(&buffer[..read]).map_err(error)?;
            transferred += read as u64;
        }
        if transferred == 0 || total.is_some_and(|total| total != transferred) {
            return Err("The package download is incomplete".into());
        }
        part.sync_all().map_err(error)?;
        return Ok(());
    }
}

fn send(
    client: &Client,
    original: &Url,
    resume: Option<&Resume>,
    offset: u64,
    cancel: &AtomicBool,
) -> Result<(Response, Url, bool), String> {
    let mut url = original.clone();
    for _ in 0..=8 {
        check_cancel(cancel)?;
        if !official_https(&url) {
            return Err("The package redirected to an unapproved HTTPS host".into());
        }
        let mut request = client.get(url.clone()).header(ACCEPT_ENCODING, "identity");
        let saved = resume.filter(|saved| saved.resource == resource_key(&url));
        if let Some(saved) = saved {
            request = request
                .header(RANGE, format!("bytes={offset}-"))
                .header(IF_RANGE, &saved.etag);
        }
        let response = request.send();
        check_cancel(cancel)?;
        let response = response.map_err(error)?;
        match response.status() {
            StatusCode::MOVED_PERMANENTLY
            | StatusCode::FOUND
            | StatusCode::SEE_OTHER
            | StatusCode::TEMPORARY_REDIRECT
            | StatusCode::PERMANENT_REDIRECT => {
                let location = response
                    .headers()
                    .get(LOCATION)
                    .and_then(|value| value.to_str().ok())
                    .ok_or("Missing or invalid redirect URL")?;
                url = url.join(location).map_err(error)?;
                url.set_fragment(None);
            }
            _ => return Ok((response, url, saved.is_some())),
        }
    }
    Err("Too many package redirects".into())
}

fn official_https(url: &Url) -> bool {
    safe_https(url)
        && url
            .domain()
            .is_some_and(|host| VENDOR_HOSTS.contains(&host) || microsoft_host(host))
}

fn safe_https(url: &Url) -> bool {
    url.scheme() == "https"
        && url.port().is_none()
        && url.username().is_empty()
        && url.password().is_none()
}

fn microsoft_host(host: &str) -> bool {
    DOMAINS.iter().any(|domain| {
        host == *domain
            || host
                .strip_suffix(domain)
                .is_some_and(|prefix| prefix.ends_with('.'))
    })
}

pub(super) fn windows_update_package(input: &str) -> Option<(String, Url)> {
    let mut url = Url::parse(input).ok()?;
    if url.scheme() == "http" {
        url.set_scheme("https").ok()?;
    }
    if !safe_https(&url) || !url.domain().is_some_and(microsoft_host) {
        return None;
    }
    url.set_fragment(None);
    let filename = url.path_segments()?.next_back()?.to_owned();
    let extension = filename.rsplit_once('.')?.1;
    if !extension.eq_ignore_ascii_case("cab") && !extension.eq_ignore_ascii_case("zip") {
        return None;
    }
    Some((filename, url))
}

fn content_range(value: &str) -> Option<(u64, u64, u64)> {
    let (range, total) = value.strip_prefix("bytes ")?.split_once('/')?;
    let (start, end) = range.split_once('-')?;
    Some((start.parse().ok()?, end.parse().ok()?, total.parse().ok()?))
}

fn strong_etag(value: &str) -> bool {
    let bytes = value.as_bytes();
    bytes.len() >= 2
        && bytes.first() == Some(&b'"')
        && bytes.last() == Some(&b'"')
        && bytes[1..bytes.len() - 1]
            .iter()
            .all(|byte| *byte == 0x21 || (0x23..=0x7e).contains(byte))
}

fn resource_key(url: &Url) -> String {
    hex::encode(Sha256::digest(url.as_str().as_bytes()))
}

fn read_resume(path: &Path) -> Option<Resume> {
    let file = File::open(path).ok()?;
    let resume: Resume = serde_json::from_reader(file.take(8193)).ok()?;
    (resume.resource.len() == 64 && strong_etag(&resume.etag)).then_some(resume)
}

fn write_resume(path: &Path, resume: &Resume) -> Result<(), String> {
    let mut temporary =
        tempfile::NamedTempFile::new_in(path.parent().ok_or("Invalid download path")?)
            .map_err(error)?;
    serde_json::to_writer(&mut temporary, resume).map_err(error)?;
    temporary.as_file().sync_all().map_err(error)?;
    temporary.persist(path).map_err(error)?;
    Ok(())
}

fn reset(part: &mut File, metadata: &Path) -> Result<(), String> {
    remove_metadata(metadata)?;
    part.set_len(0).map_err(error)?;
    part.sync_all().map_err(error)
}

fn remove_metadata(path: &Path) -> Result<(), String> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(error(err)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_full_microsoft_archives_are_offered_from_windows_update() {
        let (name, url) = windows_update_package(
            "http://catalog.s.download.windowsupdate.com/path/Driver.CAB?token=x#ignored",
        )
        .unwrap();
        assert_eq!(name, "Driver.CAB");
        assert_eq!(
            url.as_str(),
            "https://catalog.s.download.windowsupdate.com/path/Driver.CAB?token=x"
        );
        for unsupported in [
            "https://download.windowsupdate.com.example.com/driver.cab",
            "https://download.windowsupdate.com:333/driver.cab",
            "https://user@download.windowsupdate.com/driver.cab",
            "https://download.windowsupdate.com/driver.psf",
            "https://dl.dell.com/driver.zip",
            "file:///path/driver.cab",
        ] {
            assert!(
                windows_update_package(unsupported).is_none(),
                "{unsupported}"
            );
        }
    }

    #[test]
    fn download_hosts_and_ranges_are_checked() {
        assert!(official_https(
            &Url::parse("https://catalog.s.download.windowsupdate.com/a.cab").unwrap()
        ));
        assert!(official_https(
            &Url::parse("https://ftp.hp.com/a.zip").unwrap()
        ));
        for rejected in [
            "http://windowsupdate.com/a",
            "https://notwindowsupdate.com/a",
            "https://windowsupdate.com.example/a",
            "https://windowsupdate.com:8443/a",
            "https://account@windowsupdate.com/a",
        ] {
            assert!(!official_https(&Url::parse(rejected).unwrap()));
        }
        assert_eq!(content_range("bytes 5-9/10"), Some((5, 9, 10)));
        assert_eq!(content_range("bytes 5-9/*"), None);
        assert!(strong_etag("\"strong\""));
        assert!(!strong_etag("W/\"weak\""));
    }

    #[test]
    fn download_cache_keeps_only_the_current_and_recent_packages() {
        let cache = tempfile::tempdir().unwrap();
        let current = format!("{:064x}", 0);
        for id in 0..=RETAINED_KEYS + 3 {
            fs::write(cache.path().join(format!("{id:064x}.cab")), [1]).unwrap();
        }
        prune_cache(cache.path(), &current).unwrap();
        assert!(cache.path().join(format!("{current}.cab")).is_file());
        assert_eq!(
            fs::read_dir(cache.path()).unwrap().count(),
            RETAINED_KEYS + 1
        );
    }
}
