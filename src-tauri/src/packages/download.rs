use super::{
    InspectionProgress, MAX_PACKAGE, PackageReport, archive, check_cancel, checked_metadata, error,
    inspect_cancellable, work_directory,
};
use crate::inventory::InventorySnapshot;
use reqwest::header::{
    ACCEPT_ENCODING, CONTENT_ENCODING, CONTENT_RANGE, ETAG, IF_RANGE, LOCATION, RANGE, RETRY_AFTER,
};
use reqwest::{Client, Response, StatusCode, Url, redirect};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fs::{self, File, OpenOptions, TryLockError};
use std::future::Future;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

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
const IO_TIMEOUT: Duration = Duration::from_secs(45);
const CANCEL_POLL: Duration = Duration::from_millis(50);
const PROGRESS_INTERVAL: Duration = Duration::from_millis(250);

#[derive(Serialize, Deserialize)]
struct Resume {
    resource: String,
    etag: String,
    total: Option<u64>,
}

struct TransferError {
    message: String,
    retry_after: Option<Duration>,
}

impl From<String> for TransferError {
    fn from(message: String) -> Self {
        Self {
            message,
            retry_after: None,
        }
    }
}

impl From<&str> for TransferError {
    fn from(message: &str) -> Self {
        message.to_owned().into()
    }
}

type FetchResult = Result<(Response, Url, bool), TransferError>;

pub(super) fn download_and_inspect(
    input: &str,
    work: &Path,
    snapshot: &InventorySnapshot,
    cancel: &AtomicBool,
    mut progress: impl FnMut(InspectionProgress),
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
                    progress(InspectionProgress::CHECKING);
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
        .read_timeout(IO_TIMEOUT)
        .build()
        .map_err(error)?;
    tauri::async_runtime::block_on(fill(
        &mut part,
        &metadata_path,
        cancel,
        &mut progress,
        async |resume, offset| send(&client, &url, resume, offset, cancel, official_https).await,
    ))?;
    check_cancel(cancel)?;
    progress(InspectionProgress::CHECKING);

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

async fn fill(
    part: &mut File,
    metadata_path: &Path,
    cancel: &AtomicBool,
    progress: &mut impl FnMut(InspectionProgress),
    mut fetch: impl AsyncFnMut(Option<&Resume>, u64) -> FetchResult,
) -> Result<(), String> {
    let mut retries = 0;
    loop {
        check_cancel(cancel)?;
        match transfer(part, metadata_path, cancel, progress, &mut fetch).await {
            Ok(()) => return Ok(()),
            Err(TransferError {
                retry_after: Some(delay),
                ..
            }) if retries < 2 => {
                let backoff = Duration::from_millis(250 << retries);
                let deadline = Instant::now() + delay.max(backoff);
                retries += 1;
                loop {
                    check_cancel(cancel)?;
                    let remaining = deadline.saturating_duration_since(Instant::now());
                    if remaining.is_zero() {
                        break;
                    }
                    tokio::time::sleep(remaining.min(CANCEL_POLL)).await;
                }
            }
            Err(failure) => return Err(failure.message),
        }
    }
}

async fn transfer(
    part: &mut File,
    metadata_path: &Path,
    cancel: &AtomicBool,
    progress: &mut impl FnMut(InspectionProgress),
    fetch: &mut impl AsyncFnMut(Option<&Resume>, u64) -> FetchResult,
) -> Result<(), TransferError> {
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
        let (mut response, effective, ranged) = fetch(resume.as_ref(), offset).await?;
        let etag = one_header(response.headers(), ETAG)
            .filter(|v| strong_etag(v))
            .map(str::to_owned);
        let range = one_header(response.headers(), CONTENT_RANGE);
        let status = response.status();
        let length = response.content_length();

        if matches!(
            status,
            StatusCode::REQUEST_TIMEOUT
                | StatusCode::TOO_MANY_REQUESTS
                | StatusCode::INTERNAL_SERVER_ERROR
                | StatusCode::BAD_GATEWAY
                | StatusCode::SERVICE_UNAVAILABLE
                | StatusCode::GATEWAY_TIMEOUT
        ) {
            return Err(TransferError {
                message: format!("Временная ошибка загрузки пакета (HTTP {status})."),
                retry_after: retry_delay(response.headers()),
            });
        }
        if status == StatusCode::PROXY_AUTHENTICATION_REQUIRED {
            return Err("Прокси-сервер требует аутентификации. Проверьте его параметры.".into());
        }
        if ranged && status == StatusCode::RANGE_NOT_SATISFIABLE {
            let total = range
                .and_then(|value| value.strip_prefix("bytes */"))
                .and_then(|s| s.parse::<u64>().ok());
            if resume.as_ref().is_some_and(|saved| {
                total == Some(offset)
                    && saved.total.is_none_or(|total| total == offset)
                    && etag.as_ref() == Some(&saved.etag)
            }) {
                progress(InspectionProgress::downloading(offset, total));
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
            return Err(format!("Package server returned HTTP {status}").into());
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
        progress(InspectionProgress::downloading(transferred, total));
        let mut last_progress = Instant::now();
        loop {
            let Some(chunk) = wait_for_network(cancel, response.chunk())
                .await?
                .map_err(|_| interrupted_transfer())?
            else {
                break;
            };
            if chunk.len() as u64 > limit - transferred {
                reset(part, metadata_path)?;
                return Err("The download exceeds its declared or allowed size".into());
            }
            part.write_all(&chunk).map_err(error)?;
            transferred += chunk.len() as u64;
            if last_progress.elapsed() >= PROGRESS_INTERVAL {
                progress(InspectionProgress::downloading(transferred, total));
                last_progress = Instant::now();
            }
        }
        if transferred == 0 || total.is_some_and(|total| total != transferred) {
            return Err(interrupted_transfer());
        }
        part.sync_all().map_err(error)?;
        return Ok(());
    }
}

async fn wait_for_network<T>(
    cancel: &AtomicBool,
    operation: impl Future<Output = T>,
) -> Result<T, String> {
    let mut operation = std::pin::pin!(operation);
    check_cancel(cancel)?;
    loop {
        // Keep polling the same request or body read until completion or cancellation.
        let result = tokio::time::timeout(CANCEL_POLL, operation.as_mut()).await;
        check_cancel(cancel)?;
        if let Ok(result) = result {
            return Ok(result);
        }
    }
}

async fn send(
    client: &Client,
    original: &Url,
    resume: Option<&Resume>,
    offset: u64,
    cancel: &AtomicBool,
    allowed: impl Fn(&Url) -> bool,
) -> FetchResult {
    let mut url = original.clone();
    for _ in 0..=8 {
        check_cancel(cancel)?;
        if !allowed(&url) {
            return Err("The package redirected to an unapproved HTTPS host".into());
        }
        let mut request = client.get(url.clone()).header(ACCEPT_ENCODING, "identity");
        let saved = resume.filter(|saved| saved.resource == resource_key(&url));
        if let Some(saved) = saved {
            request = request
                .header(RANGE, format!("bytes={offset}-"))
                .header(IF_RANGE, &saved.etag);
        }
        let response = wait_for_network(cancel, tokio::time::timeout(IO_TIMEOUT, request.send()))
            .await?
            .map_err(|_| TransferError {
                message: "Истекло время ожидания ответа сервера пакета.".into(),
                retry_after: Some(Duration::ZERO),
            })?;
        let response = response.map_err(|failure| {
            let retry = failure.is_timeout() || failure.is_connect() || failure.is_request();
            TransferError {
                message: error(failure.without_url()),
                retry_after: retry.then_some(Duration::ZERO),
            }
        })?;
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

fn interrupted_transfer() -> TransferError {
    TransferError {
        message: "Передача пакета прервалась до завершения.".into(),
        retry_after: Some(Duration::ZERO),
    }
}

fn one_header(
    headers: &reqwest::header::HeaderMap,
    name: reqwest::header::HeaderName,
) -> Option<&str> {
    let values = headers.get_all(name);
    let mut values = values.iter();
    let value = values.next()?.to_str().ok()?;
    values.next().is_none().then_some(value)
}

fn retry_delay(headers: &reqwest::header::HeaderMap) -> Option<Duration> {
    if !headers.contains_key(RETRY_AFTER) {
        return Some(Duration::ZERO);
    }
    let value = one_header(headers, RETRY_AFTER)?;
    let delay = if let Ok(seconds) = value.parse::<u64>() {
        Duration::from_secs(seconds)
    } else {
        let date =
            time::OffsetDateTime::parse(value, &time::format_description::well_known::Rfc2822)
                .ok()?;
        (date - time::OffsetDateTime::now_utc())
            .try_into()
            .unwrap_or(Duration::ZERO)
    };
    (delay <= Duration::from_secs(8)).then_some(delay)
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

pub(crate) fn resource_key(url: &Url) -> String {
    hex::encode(Sha256::digest(url.as_str().as_bytes()))
}

fn read_resume(path: &Path) -> Option<Resume> {
    let file = File::open(path).ok()?;
    let resume: Resume = serde_json::from_reader(file.take(8193)).ok()?;
    (resume.resource.len() == 64
        && resume.resource.bytes().all(|byte| byte.is_ascii_hexdigit())
        && strong_etag(&resume.etag))
    .then_some(resume)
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
    use std::io::{BufRead, BufReader};
    use std::net::TcpListener;
    use std::sync::{Arc, atomic::Ordering, mpsc};
    use std::thread;

    fn serve(
        replies: Vec<&'static str>,
        after_reply: impl Fn() + Send + 'static,
    ) -> (Url, thread::JoinHandle<Vec<String>>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = Url::parse(&format!(
            "http://{}/driver.cab",
            listener.local_addr().unwrap()
        ))
        .unwrap();
        listener.set_nonblocking(true).unwrap();
        let server = thread::spawn(move || {
            let mut requests = Vec::new();
            for reply in replies {
                let until = Instant::now() + Duration::from_secs(5);
                let mut stream = loop {
                    match listener.accept() {
                        Ok((stream, _)) => break stream,
                        Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                            if Instant::now() >= until {
                                return requests;
                            }
                            thread::sleep(Duration::from_millis(5));
                        }
                        Err(error) => panic!("Fixture connection failed: {error}"),
                    }
                };
                stream.set_nonblocking(false).unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(3)))
                    .unwrap();
                let mut request = String::new();
                let mut reader = BufReader::new(&stream);
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).unwrap() == 0 || line == "\r\n" {
                        break;
                    }
                    request.push_str(&line);
                }
                requests.push(request.to_ascii_lowercase());
                stream.write_all(reply.as_bytes()).unwrap();
                after_reply();
            }
            requests
        });
        (url, server)
    }

    fn fixture_client() -> Client {
        Client::builder()
            .no_proxy()
            .redirect(redirect::Policy::none())
            .timeout(Duration::from_secs(3))
            .build()
            .unwrap()
    }

    fn fixture(
        replies: Vec<&'static str>,
        existing: &[u8],
        resume_size: Option<u64>,
    ) -> (
        Result<(), String>,
        Vec<u8>,
        Vec<String>,
        Vec<InspectionProgress>,
    ) {
        let (url, server) = serve(replies, || {});
        let client = fixture_client();
        let dir = tempfile::tempdir().unwrap();
        let meta = dir.path().join("download.resume");
        let path = dir.path().join("download.part");
        fs::write(&path, existing).unwrap();
        if let Some(total) = resume_size {
            write_resume(
                &meta,
                &Resume {
                    resource: resource_key(&url),
                    etag: "\"v1\"".into(),
                    total: Some(total),
                },
            )
            .unwrap();
        }
        let mut part = OpenOptions::new()
            .read(true)
            .write(true)
            .open(&path)
            .unwrap();
        let cancel = AtomicBool::new(false);
        let mut frames = Vec::new();
        let result = tauri::async_runtime::block_on(fill(
            &mut part,
            &meta,
            &cancel,
            &mut |frame: InspectionProgress| {
                assert_eq!(frame.phase, "downloading");
                assert_eq!(frame.received, fs::metadata(&path).unwrap().len());
                frames.push(frame);
            },
            async |saved, offset| {
                send(&client, &url, saved, offset, &cancel, |allowed| {
                    allowed.origin() == url.origin()
                })
                .await
            },
        ));
        (
            result,
            fs::read(path).unwrap(),
            server.join().unwrap(),
            frames,
        )
    }

    #[test]
    fn interrupted_response_resumes_with_the_matching_range_and_etag() {
        let (result, bytes, requests, frames) = fixture(
            vec![
                "HTTP/1.1 200 OK\r\nContent-Length: 10\r\nETag: \"v1\"\r\nConnection: close\r\n\r\nabcde",
                "HTTP/1.1 206 Partial Content\r\nContent-Length: 5\r\nContent-Range: bytes 5-9/10\r\nETag: \"v1\"\r\nConnection: close\r\n\r\nfghij",
            ],
            b"",
            None,
        );
        result.unwrap();
        assert_eq!(bytes, b"abcdefghij");
        assert_eq!(requests.len(), 2);
        assert!(!requests[0].contains("\r\nrange:"));
        assert!(requests[1].contains("\r\nrange: bytes=5-\r\n"));
        assert!(requests[1].contains("\r\nif-range: \"v1\"\r\n"));
        assert_eq!((frames[0].received, frames[0].total), (0, Some(10)));
        assert!(
            frames
                .iter()
                .any(|frame| (frame.received, frame.total) == (5, Some(10)))
        );
    }

    #[test]
    fn interrupted_response_with_a_weak_validator_restarts_from_zero() {
        let (result, bytes, requests, _) = fixture(
            vec![
                "HTTP/1.1 200 OK\r\nContent-Length: 10\r\nETag: W/\"v1\"\r\nConnection: close\r\n\r\nabcde",
                "HTTP/1.1 200 OK\r\nContent-Length: 10\r\nConnection: close\r\n\r\nABCDEFGHIJ",
            ],
            b"",
            None,
        );
        result.unwrap();
        assert_eq!(bytes, b"ABCDEFGHIJ");
        assert_eq!(requests.len(), 2);
        assert!(!requests[1].contains("\r\nrange:"));
    }

    #[test]
    fn retry_after_respects_a_server_delay_or_declines_automatic_retry() {
        let mut headers = reqwest::header::HeaderMap::new();
        headers.insert(RETRY_AFTER, "2".parse().unwrap());
        assert_eq!(retry_delay(&headers), Some(Duration::from_secs(2)));
        headers.insert(
            RETRY_AFTER,
            "Sun, 06 Nov 1994 08:49:37 GMT".parse().unwrap(),
        );
        assert_eq!(retry_delay(&headers), Some(Duration::ZERO));
        headers.insert(RETRY_AFTER, "120".parse().unwrap());
        assert_eq!(retry_delay(&headers), None);
        headers.insert(RETRY_AFTER, "2".parse().unwrap());
        headers.append(RETRY_AFTER, "3".parse().unwrap());
        assert_eq!(retry_delay(&headers), None);
    }

    #[test]
    fn invalid_resume_or_changed_representation_restarts_cleanly() {
        const FULL: &str = "HTTP/1.1 200 OK\r\nContent-Length: 10\r\nETag: \"v2\"\r\nConnection: close\r\n\r\nABCDEFGHIJ";
        for replies in [
            vec![FULL],
            vec![
                "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 5-9/10\r\nContent-Length: 5\r\nETag: \"v2\"\r\nConnection: close\r\n\r\nFGHIJ",
                FULL,
            ],
            vec![
                "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 4-9/10\r\nContent-Length: 6\r\nETag: \"v1\"\r\nConnection: close\r\n\r\nEFGHIJ",
                FULL,
            ],
            vec![
                "HTTP/1.1 416 Range Not Satisfiable\r\nContent-Range: bytes */10\r\nContent-Length: 0\r\nETag: \"v1\"\r\nConnection: close\r\n\r\n",
                FULL,
            ],
            vec![
                "HTTP/1.1 302 Found\r\nLocation: /new.cab\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                FULL,
            ],
        ] {
            let count = replies.len();
            let (result, bytes, requests, frames) = fixture(replies, b"abcde", Some(10));
            result.unwrap();
            assert_eq!(bytes, b"ABCDEFGHIJ");
            assert_eq!(requests.len(), count);
            assert!(requests[0].contains("\r\nrange: bytes=5-\r\n"));
            assert_eq!((frames[0].received, frames[0].total), (0, Some(10)));
            if count > 1 {
                assert!(!requests[1].contains("\r\nrange:"));
                assert!(!requests[1].contains("\r\nif-range:"));
            }
        }
        let (result, bytes, requests, frames) = fixture(
            vec![
                "HTTP/1.1 416 Range Not Satisfiable\r\nContent-Range: bytes */10\r\nContent-Length: 0\r\nETag: \"v1\"\r\nConnection: close\r\n\r\n",
            ],
            b"abcdefghij",
            Some(10),
        );
        result.unwrap();
        assert_eq!(bytes, b"abcdefghij");
        assert!(requests[0].contains("\r\nrange: bytes=10-\r\n"));
        assert_eq!(frames.len(), 1);
        assert_eq!((frames[0].received, frames[0].total), (10, Some(10)));
    }

    #[test]
    fn temporary_service_failure_retries_but_proxy_authentication_does_not() {
        const BUSY: &str = "HTTP/1.1 503 Service Unavailable\r\nRetry-After: 0\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
        let (result, bytes, requests, _) = fixture(
            vec![
                BUSY,
                "HTTP/1.1 200 OK\r\nContent-Length: 4\r\nConnection: close\r\n\r\nMSCF",
            ],
            b"",
            None,
        );
        result.unwrap();
        assert_eq!(bytes, b"MSCF");
        assert_eq!(requests.len(), 2);
        let (result, _, requests, frames) = fixture(vec![BUSY, BUSY, BUSY], b"", None);
        assert!(result.unwrap_err().contains("503"));
        assert_eq!(requests.len(), 3);
        assert!(frames.is_empty());

        let (result, _, requests, _) = fixture(
            vec![
                "HTTP/1.1 407 Proxy Authentication Required\r\nProxy-Authenticate: Basic realm=\"test\"\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            ],
            b"",
            None,
        );
        assert!(result.unwrap_err().contains("Прокси"));
        assert_eq!(requests.len(), 1);
    }

    #[test]
    fn cancellation_stops_a_pending_retry() {
        let dir = tempfile::tempdir().unwrap();
        let mut part = File::create(dir.path().join("download.part")).unwrap();
        let cancel = AtomicBool::new(false);
        let mut attempts = 0;
        let result = tauri::async_runtime::block_on(fill(
            &mut part,
            &dir.path().join("download.resume"),
            &cancel,
            &mut |_| {},
            async |_, _| {
                attempts += 1;
                cancel.store(true, Ordering::Release);
                Err(interrupted_transfer())
            },
        ));
        assert_eq!(attempts, 1);
        assert!(result.unwrap_err().contains("отменена"));
        assert_eq!(part.metadata().unwrap().len(), 0);
    }

    fn cancel_stalled_transfer(reply: &'static str, expected: &[u8]) -> Option<Resume> {
        let dir = tempfile::tempdir().unwrap();
        let meta = dir.path().join("download.resume");
        let path = dir.path().join("download.part");
        let mut part = File::create(&path).unwrap();
        let cancel = Arc::new(AtomicBool::new(false));
        let server_cancel = cancel.clone();
        let server_path = path.clone();
        let expected_len = expected.len() as u64;
        let (cancelled, cancelled_at) = mpsc::channel();
        let (release, released) = mpsc::channel();
        let (url, server) = serve(vec![reply], move || {
            let deadline = Instant::now() + Duration::from_secs(2);
            while fs::metadata(&server_path).unwrap().len() < expected_len {
                assert!(Instant::now() < deadline, "Body prefix was not written");
                thread::sleep(Duration::from_millis(5));
            }
            // Let the client start waiting while the server keeps the response open.
            thread::sleep(2 * CANCEL_POLL);
            let now = Instant::now();
            server_cancel.store(true, Ordering::Release);
            cancelled.send(now).unwrap();
            let _ = released.recv_timeout(Duration::from_secs(4));
        });

        let client = fixture_client();
        let result = tauri::async_runtime::block_on(fill(
            &mut part,
            &meta,
            &cancel,
            &mut |_| {},
            async |saved, offset| {
                send(&client, &url, saved, offset, &cancel, |allowed| {
                    allowed.origin() == url.origin()
                })
                .await
            },
        ));
        let finished = Instant::now();
        let _ = release.send(());
        assert_eq!(server.join().unwrap().len(), 1);
        assert!(result.unwrap_err().contains("отменена"));
        let elapsed = finished.duration_since(cancelled_at.recv().unwrap());
        assert!(
            elapsed < Duration::from_secs(1),
            "Cancellation took {elapsed:?}"
        );
        assert_eq!(fs::read(path).unwrap(), expected);
        let resume = read_resume(&meta);
        if let Some(resume) = &resume {
            assert_eq!(resume.resource, resource_key(&url));
        }
        resume
    }

    #[test]
    fn cancellation_interrupts_a_stalled_response_header() {
        assert!(cancel_stalled_transfer("HTTP/1.1 200 OK\r\nContent-Length:", b"").is_none());
    }

    #[test]
    fn cancellation_interrupts_a_stalled_body_and_preserves_partial_download() {
        let resume = cancel_stalled_transfer(
            "HTTP/1.1 200 OK\r\nContent-Length: 10\r\nETag: \"v1\"\r\nConnection: close\r\n\r\nabcde",
            b"abcde",
        )
        .unwrap();
        assert_eq!(resume.etag, "\"v1\"");
        assert_eq!(resume.total, Some(10));
    }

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
