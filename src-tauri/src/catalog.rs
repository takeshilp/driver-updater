//! Microsoft Update Catalog search inside the app.
//!
//! Two read-only requests against fixed catalog URLs: `Search.aspx` (a results table) and `DownloadDialog.aspx` (the file URL of one
//! update). The HTML is untrusted text: the rows become display strings, and the only value that leaves this module as an action is a
//! download URL that passes `packages::windows_update_package` (Microsoft hosts, https, `.cab`/`.zip`). The UI hands that URL to the
//! existing pasted-link path (`inspect_package`), so the download, the signature checks and the binding chain are unchanged.

use crate::{inventory::Device, packages};
use reqwest::{
    Url,
    blocking::{Client, RequestBuilder},
    redirect::Policy,
};
use serde::Serialize;
use std::{
    io::Read,
    time::{Duration, Instant},
};

const SEARCH: &str = "https://www.catalog.update.microsoft.com/Search.aspx";
const DOWNLOAD: &str = "https://www.catalog.update.microsoft.com/DownloadDialog.aspx";
const MAX_QUERIES: usize = 4;
const MAX_ROWS: usize = 100;
const MAX_PAGE: u64 = 2 * 1024 * 1024;
const MAX_FIELD: usize = 512;
const MAX_ID: usize = 200;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(15);
// shortcut: no cancel; MAX_QUERIES and a 20 s budget (each request's timeout is the budget left) bound the wait, upgrade if users wait on slow networks
const BUDGET: Duration = Duration::from_secs(20);

const TABLE_ID: &str = "id=\"ctl00_catalogBody_updateMatches\"";
const NO_RESULTS: &str = "id=\"ctl00_catalogBody_noResultText\"";
const ROW_START: &str = "<tr id=\"";

const CHANGED: &str = "Страница каталога Microsoft изменилась, приложение не может её прочитать.";
const UNAVAILABLE: &str = "Каталог Microsoft недоступен. Проверьте подключение к интернету.";
const SLOW: &str = "Каталог Microsoft отвечает слишком долго.";
const NO_LINK: &str = "Каталог Microsoft не дал ссылку на пакет CAB.";
const MANY_FILES: &str = "У обновления в каталоге несколько файлов. Откройте его в браузере.";
const BAD_ID: &str = "Неверный идентификатор обновления каталога.";

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct CatalogSearch {
    /// Every id the device can be searched by, most specific first (empty: not searchable in the app).
    queries: Vec<String>,
    /// The id that returned rows.
    query: Option<String>,
    /// Rows read from the first page, before duplicates are merged.
    rows: usize,
    total: Option<u64>,
    max_package: u64,
    entries: Vec<CatalogEntry>,
}

#[derive(Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct CatalogEntry {
    update_id: String,
    title: String,
    products: String,
    classification: String,
    /// `YYYY-MM-DD`.
    last_updated: Option<String>,
    version: Option<String>,
    size: Option<u64>,
    /// `newer`, `same`, `older` or `unknown`: display only, the install gate stays in `preview()`.
    comparison: &'static str,
}

/// Rows of the first results page and the catalog's total count.
type Page = (Vec<Row>, Option<u64>);

#[derive(Debug)]
struct Row {
    update_id: String,
    title: String,
    products: String,
    classification: String,
    last_updated: Option<String>,
    version: Option<String>,
    size: Option<u64>,
}

pub(crate) fn search_url(id: &str) -> Result<String, String> {
    let mut url = Url::parse(SEARCH).map_err(|error| error.to_string())?;
    url.query_pairs_mut().append_pair("q", id);
    Ok(url.to_string())
}

/// Hardware then compatible ids (Windows' order, most specific first) that name a vendor and a device.
pub(crate) fn queries(device: &Device) -> Vec<String> {
    // shortcut: ids without a vendor and device token (ACPI\PNP0C0A) are not searched in-app, upgrade if such devices need it; the browser fallback stays
    let mut result: Vec<String> = Vec::new();
    for id in device.hardware_ids.iter().chain(&device.compatible_ids) {
        if result.len() == MAX_QUERIES {
            break;
        }
        if searchable(id) && !result.iter().any(|known| known.eq_ignore_ascii_case(id)) {
            result.push(id.clone());
        }
    }
    result
}

fn searchable(id: &str) -> bool {
    if id.is_empty() || id.len() > MAX_ID || !id.bytes().all(|byte| (0x20..0x7f).contains(&byte)) {
        return false;
    }
    let upper = id.to_ascii_uppercase();
    let has = |prefix: &str| {
        upper
            .split(['\\', '&'])
            .any(|token| token.starts_with(prefix))
    };
    !has("CC_") && ((has("VEN_") && has("DEV_")) || (has("VID_") && has("PID_")))
}

/// The id the browser button may open: one of `queries(device)`, never a free string from the UI.
pub(crate) fn checked_query(device: &Device, query: &str) -> Result<String, String> {
    queries(device)
        .into_iter()
        .find(|known| known.eq_ignore_ascii_case(query))
        .ok_or_else(|| "Этот идентификатор не относится к выбранному устройству.".to_string())
}

pub(crate) fn search(device: &Device) -> Result<CatalogSearch, String> {
    let queries = queries(device);
    let mut found = None;
    if !queries.is_empty() {
        let session = Session::new()?;
        for query in &queries {
            let html = session.send(session.client.get(search_url(query)?), CHANGED)?;
            if let Some((rows, total)) = parse_results(&html)? {
                found = Some((query.clone(), rows, total));
                break;
            }
        }
    }
    let (query, rows, total) = match found {
        Some((query, rows, total)) => (Some(query), rows, total),
        None => (None, Vec::new(), None),
    };
    let row_count = rows.len();
    Ok(CatalogSearch {
        queries,
        query,
        rows: row_count,
        total,
        max_package: packages::MAX_PACKAGE,
        entries: collapse(rows, device),
    })
}

/// The one validated, normalized package URL of a catalog update.
pub(crate) fn download_url(update_id: &str) -> Result<String, String> {
    if !guid(update_id) {
        return Err(BAD_ID.into());
    }
    let update_id = update_id.to_ascii_lowercase();
    let session = Session::new()?;
    let body = format!("updateIDs=%5B%7B%22updateID%22%3A%22{update_id}%22%7D%5D");
    let request = session
        .client
        .post(DOWNLOAD)
        .header("Content-Type", "application/x-www-form-urlencoded")
        .body(body);
    parse_download(&session.send(request, NO_LINK)?, &update_id)
}

struct Session {
    client: Client,
    started: Instant,
}

impl Session {
    fn new() -> Result<Self, String> {
        let client = Client::builder()
            .user_agent("DriverUpdater")
            .https_only(true)
            .redirect(Policy::none())
            .connect_timeout(Duration::from_secs(10))
            .build()
            .map_err(|_| UNAVAILABLE.to_string())?;
        Ok(Self {
            client,
            started: Instant::now(),
        })
    }

    /// Sends one request inside the budget; `on_redirect` is the error for a 3xx (the catalog redirects bad requests to an error page).
    fn send(&self, request: RequestBuilder, on_redirect: &str) -> Result<String, String> {
        let left = BUDGET.saturating_sub(self.started.elapsed());
        if left < Duration::from_secs(1) {
            return Err(SLOW.into());
        }
        let response = request
            .timeout(left.min(REQUEST_TIMEOUT))
            .send()
            .map_err(|error| net_error(error.is_timeout()))?;
        let status = response.status();
        if status.is_redirection() {
            return Err(on_redirect.into());
        }
        if !status.is_success() {
            return Err(format!(
                "Каталог Microsoft ответил с ошибкой (HTTP {}).",
                status.as_u16()
            ));
        }
        let mut body = Vec::new();
        response
            .take(MAX_PAGE + 1)
            .read_to_end(&mut body)
            .map_err(|error| net_error(error.kind() == std::io::ErrorKind::TimedOut))?;
        if body.len() as u64 > MAX_PAGE {
            return Err(CHANGED.into());
        }
        String::from_utf8(body).map_err(|_| CHANGED.to_string())
    }
}

fn net_error(timeout: bool) -> String {
    if timeout { SLOW } else { UNAVAILABLE }.into()
}

/// `Ok(None)` is the catalog's "no results" page; any other unknown page is an error so the UI can fall back to the browser.
fn parse_results(html: &str) -> Result<Option<Page>, String> {
    // shortcut: only the first results page (25 newest rows) is read, upgrade with the page's postback paging when older drivers are needed
    let Some(start) = html.find(TABLE_ID) else {
        return if html.contains(NO_RESULTS) {
            Ok(None)
        } else {
            Err(CHANGED.into())
        };
    };
    let table = &html[start..];
    let table = &table[..table.find("</table>").unwrap_or(table.len())];
    // One forward pass: a row runs from its `<tr id="` to the next one, and every cell is searched only inside its row.
    let mut starts: Vec<usize> = table
        .match_indices(ROW_START)
        .map(|(position, _)| position)
        .take(MAX_ROWS + 2)
        .collect();
    starts.push(table.len());
    let mut rows = Vec::new();
    for pair in starts.windows(2) {
        let slice = &table[pair[0]..pair[1]];
        if slice[ROW_START.len()..].starts_with("headerRow\"") {
            continue;
        }
        if rows.len() == MAX_ROWS {
            return Err(CHANGED.into());
        }
        rows.push(parse_row(slice)?);
    }
    if rows.is_empty() {
        return Err(CHANGED.into());
    }
    let total = html
        .find("id=\"ctl00_catalogBody_searchDuration\">")
        .and_then(|position| {
            let text = &html[position..];
            let text = &text[text.find('>')? + 1..];
            let text = text[..text.find('<')?].split(" of ").nth(1)?;
            text.split(|c: char| !c.is_ascii_digit())
                .next()?
                .parse()
                .ok()
        });
    Ok(Some((rows, total)))
}

fn parse_row(slice: &str) -> Result<Row, String> {
    let rest = &slice[ROW_START.len()..];
    let id = &rest[..rest.find('"').ok_or(CHANGED)?];
    let (update_id, number) = id.split_once("_R").ok_or(CHANGED)?;
    if !guid(update_id) || number.is_empty() || !number.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(CHANGED.into());
    }
    let cell =
        |column: u8| cell_html(slice, &format!("{update_id}_C{column}_R{number}")).map(clean_text);
    let title = cell(1).filter(|title| !title.is_empty()).ok_or(CHANGED)?;
    let version = cell(5).filter(|version| !version.is_empty() && version != "n/a");
    // shortcut: the Version column only; "n/a" rows show no version, upgrade by reading the version from the title if users ask
    let size = cell_html(slice, &format!("{update_id}_originalSize"))
        .and_then(|text| text.split('<').next()?.trim().parse().ok());
    Ok(Row {
        update_id: update_id.to_ascii_lowercase(),
        title,
        products: cell(2).unwrap_or_default(),
        classification: cell(3).unwrap_or_default(),
        last_updated: cell(4).and_then(|date| iso_date(&date)),
        version,
        size,
    })
}

/// The raw HTML after the opening tag of the element with this id, up to `</td>` (or the end of the row).
fn cell_html<'a>(slice: &'a str, id: &str) -> Option<&'a str> {
    let marker = format!("id=\"{id}\"");
    let from = slice.find(&marker)? + marker.len();
    let inner = &slice[from..];
    let inner = &inner[inner.find('>')? + 1..];
    Some(&inner[..inner.find("</td>").unwrap_or(inner.len())])
}

/// Plain display text: tags dropped, the entities seen on real pages decoded once, control characters and runs of spaces collapsed.
fn clean_text(html: &str) -> String {
    let mut text = String::with_capacity(html.len().min(MAX_FIELD * 4));
    let mut in_tag = false;
    for c in html.chars() {
        match c {
            '<' => in_tag = true,
            '>' if in_tag => in_tag = false,
            _ if !in_tag => text.push(c),
            _ => {}
        }
    }
    let mut decoded = String::with_capacity(text.len());
    let mut rest = text.as_str();
    while let Some(position) = rest.find('&') {
        decoded.push_str(&rest[..position]);
        rest = &rest[position..];
        let entity = [
            ("&amp;", '&'),
            ("&lt;", '<'),
            ("&gt;", '>'),
            ("&quot;", '"'),
            ("&#39;", '\''),
            ("&nbsp;", ' '),
        ]
        .into_iter()
        .find(|(name, _)| rest.starts_with(name));
        match entity {
            Some((name, value)) => {
                decoded.push(value);
                rest = &rest[name.len()..];
            }
            None => {
                decoded.push('&');
                rest = &rest[1..];
            }
        }
    }
    decoded.push_str(rest);
    let decoded: String = decoded
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    decoded
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(MAX_FIELD)
        .collect()
}

/// `M/D/YYYY` to `YYYY-MM-DD`.
fn iso_date(value: &str) -> Option<String> {
    let mut parts = value.split('/').map(|part| part.parse::<u32>().ok());
    let (month, day, year) = (parts.next()??, parts.next()??, parts.next()??);
    (parts.next().is_none()
        && (1..=12).contains(&month)
        && (1..=31).contains(&day)
        && (1990..=2200).contains(&year))
    .then(|| format!("{year:04}-{month:02}-{day:02}"))
}

/// One entry per package: a package is listed once per Windows release with identical data, so rows with the same title, version, date and
/// size merge into the first row's update id and their products are joined.
fn collapse(rows: Vec<Row>, device: &Device) -> Vec<CatalogEntry> {
    // shortcut: rows for other Windows releases collapse to the first update id, upgrade by matching Products to the Windows build if a CAB proves release-specific
    let mut entries: Vec<CatalogEntry> = Vec::new();
    for row in rows {
        if let Some(known) = entries.iter_mut().find(|entry| {
            entry.title == row.title
                && entry.version == row.version
                && entry.last_updated == row.last_updated
                && entry.size == row.size
        }) {
            if !known.products.split("; ").any(|part| part == row.products) {
                known.products.push_str("; ");
                known.products.push_str(&row.products);
            }
            continue;
        }
        entries.push(CatalogEntry {
            comparison: compare(row.version.as_deref(), device),
            update_id: row.update_id,
            title: row.title,
            products: row.products,
            classification: row.classification,
            last_updated: row.last_updated,
            version: row.version,
            size: row.size,
        });
    }
    entries
}

/// A version badge only against OEM drivers: an in-box version (`10.0.26100.x`) is numerically newer than any vendor driver, yet
/// `preview()` skips the version gate for it, so the badge would contradict the install rules.
fn compare(candidate: Option<&str>, device: &Device) -> &'static str {
    // shortcut: version badges only against OEM drivers (oem<N>.inf); in-box versions are not comparable, upgrade if the plan's inbox rules change
    let oem = device
        .driver_inf_path
        .as_deref()
        .is_some_and(crate::installation::is_oem_inf);
    let parsed = |version: Option<&str>| version.and_then(crate::installation::parse_version);
    match (
        oem,
        parsed(candidate),
        parsed(device.driver_version.as_deref()),
    ) {
        (true, Some(candidate), Some(installed)) => match candidate.cmp(&installed) {
            std::cmp::Ordering::Greater => "newer",
            std::cmp::Ordering::Equal => "same",
            std::cmp::Ordering::Less => "older",
        },
        _ => "unknown",
    }
}

fn parse_download(html: &str, update_id: &str) -> Result<String, String> {
    // shortcut: an update with several files is refused, upgrade when a driver package needs more than one file
    let quoted = |line: &str| {
        let line = &line[line.find('\'')? + 1..];
        Some(line[..line.find('\'')?].to_string())
    };
    let mut reported = None;
    let mut urls = Vec::new();
    for line in html.lines() {
        let line = line.trim();
        if let Some(rest) = line.strip_prefix("downloadInformation[0].updateID") {
            reported = quoted(rest);
        } else if let Some(rest) = line.strip_prefix("downloadInformation[0].files[")
            && let Some((_, rest)) = rest.split_once("].url")
        {
            urls.extend(quoted(rest));
        }
    }
    if !reported.is_some_and(|reported| reported.eq_ignore_ascii_case(update_id)) {
        return Err(NO_LINK.into());
    }
    match urls.as_slice() {
        [] => Err(NO_LINK.into()),
        [url] => packages::windows_update_package(url)
            .map(|(_, url)| url.to_string())
            .ok_or_else(|| NO_LINK.to_string()),
        _ => Err(MANY_FILES.into()),
    }
}

fn guid(value: &str) -> bool {
    value.len() == 36
        && value.bytes().enumerate().all(|(index, byte)| {
            if matches!(index, 8 | 13 | 18 | 23) {
                byte == b'-'
            } else {
                byte.is_ascii_hexdigit()
            }
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    const RESULTS: &str = include_str!("../fixtures/catalog/search-results.html");
    const EMPTY: &str = include_str!("../fixtures/catalog/search-empty.html");
    const DIALOG: &str = include_str!("../fixtures/catalog/download-dialog.html");
    const FIRST: &str = "0dd94a1b-0c59-489a-a747-60c071883f74";
    const FIRST_URL: &str = "https://catalog.s.download.windowsupdate.com/d/msdownload/update/driver/drvs/2026/06/6673f0b1-5eef-4ed8-bf3d-b831fe75c7e6_498295c3726ca53ad14a5e24aae7a89a2973f979.cab";

    fn device(
        inf: Option<&str>,
        version: Option<&str>,
        hardware: &[&str],
        compatible: &[&str],
    ) -> Device {
        Device {
            instance_id: "PCI\\VEN_8086&DEV_15F3\\1".into(),
            name: "Intel Ethernet".into(),
            class_name: "Net".into(),
            class_guid: "00000000-0000-0000-0000-000000000000".into(),
            manufacturer: None,
            driver_provider: None,
            driver_version: version.map(Into::into),
            driver_date: None,
            driver_inf_path: inf.map(Into::into),
            hardware_ids: hardware.iter().map(|id| id.to_string()).collect(),
            compatible_ids: compatible.iter().map(|id| id.to_string()).collect(),
            is_present: true,
            problem_code: None,
            parent_instance_id: None,
            service: None,
            matching_device_id: None,
        }
    }

    fn row_html(id: &str, title: &str) -> String {
        format!(
            "<tr id=\"{id}_R0\"><td id=\"{id}_C1_R0\"><a>{title}</a></td><td id=\"{id}_C2_R0\">P</td><td id=\"{id}_C3_R0\">C</td>\
             <td id=\"{id}_C4_R0\">1/2/2026</td><td id=\"{id}_C5_R0\">n/a</td><td><span id=\"{id}_originalSize\">5</span></td></tr>"
        )
    }

    fn page(rows: &str) -> String {
        format!(
            "<table id=\"ctl00_catalogBody_updateMatches\"><tr class=\"x\" id=\"headerRow\"></tr>{rows}</table>"
        )
    }

    #[test]
    fn parses_real_results_page() {
        let (rows, total) = parse_results(RESULTS).unwrap().unwrap();
        assert_eq!((rows.len(), total), (25, Some(839)));
        let entries = collapse(rows, &device(None, None, &[], &[]));
        assert_eq!(entries.len(), 3);
        let first = &entries[0];
        assert_eq!(first.update_id, FIRST);
        assert_eq!(first.title, "Intel Net Driver Update (2.1.5.12)");
        assert_eq!(first.classification, "Drivers (Networking)");
        assert_eq!(first.last_updated.as_deref(), Some("2026-03-23"));
        assert_eq!(first.version.as_deref(), Some("2.1.5.12"));
        assert_eq!(first.size, Some(389173));
        assert!(first.products.contains("Upgrade & Servicing Drivers"));
        assert!(first.products.contains("22H2") && first.products.contains("25H2"));
    }

    #[test]
    fn recognises_the_no_results_page() {
        assert!(parse_results(EMPTY).unwrap().is_none());
    }

    #[test]
    fn rejects_a_changed_page() {
        assert!(parse_results("<html>Service unavailable</html>").is_err());
        assert!(parse_results(&page("")).is_err());
        let no_title = format!("<tr id=\"{FIRST}_R0\"><td id=\"{FIRST}_C2_R0\">P</td></tr>");
        assert!(parse_results(&page(&no_title)).is_err());
        assert!(parse_results(&page("<tr id=\"not-a-guid_R0\"><td>x</td></tr>")).is_err());
        assert!(
            parse_results(&page(&row_html(FIRST, "T")))
                .unwrap()
                .is_some()
        );
    }

    #[test]
    fn rejects_a_page_with_too_many_rows_fast() {
        let rows: String = (0..10_000).map(|_| row_html(FIRST, "T")).collect();
        let html = page(&rows);
        assert!(html.len() > 1_500_000);
        let started = Instant::now();
        assert!(parse_results(&html).is_err());
        assert!(started.elapsed() < Duration::from_secs(1));
    }

    #[test]
    fn cleans_hostile_cells() {
        let long = "x".repeat(10_000);
        let text = clean_text(&format!(
            "<script>alert(1)</script>a &lt;img src=x onerror=1&gt;\u{7}\n\t b &amp;amp; &bogus; {long}"
        ));
        assert!(text.starts_with("alert(1)a <img src=x onerror=1> b &amp; &bogus; xxx"));
        assert!(!text.chars().any(char::is_control));
        assert_eq!(text.chars().count(), MAX_FIELD);
        assert_eq!(clean_text("<b unclosed"), "");
    }

    #[test]
    fn reads_one_download_url() {
        assert_eq!(parse_download(DIALOG, FIRST).unwrap(), FIRST_URL);
        assert_eq!(
            parse_download(DIALOG, &FIRST.to_uppercase()).unwrap(),
            FIRST_URL
        );
        let dialog = |id: &str, urls: &[&str]| {
            let mut text = format!("downloadInformation[0].updateID ='{id}';\n");
            for (index, url) in urls.iter().enumerate() {
                text += &format!("downloadInformation[0].files[{index}].url = '{url}';\n");
            }
            text
        };
        let upgraded = parse_download(
            &dialog(FIRST, &["http://download.windowsupdate.com/a/b.cab"]),
            FIRST,
        );
        assert_eq!(
            upgraded.unwrap(),
            "https://download.windowsupdate.com/a/b.cab"
        );
        for urls in [
            &["https://evil.example/x.cab"][..],
            &["https://download.windowsupdate.com/x.exe"][..],
            &[][..],
        ] {
            assert_eq!(
                parse_download(&dialog(FIRST, urls), FIRST),
                Err(NO_LINK.into())
            );
        }
        let two = [
            "https://download.windowsupdate.com/a.cab",
            "https://download.windowsupdate.com/b.cab",
        ];
        assert_eq!(
            parse_download(&dialog(FIRST, &two), FIRST),
            Err(MANY_FILES.into())
        );
        let other = dialog("cd0bf996-3647-45e3-9a0a-e02d74fb14b8", &[FIRST_URL]);
        assert_eq!(parse_download(&other, FIRST), Err(NO_LINK.into()));
    }

    #[test]
    fn queries_most_specific_first() {
        let pci = device(
            None,
            None,
            &[
                "PCI\\VEN_8086&DEV_15F3&SUBSYS_00008086&REV_03",
                "PCI\\VEN_8086&DEV_15F3&SUBSYS_00008086",
                "PCI\\VEN_8086&DEV_15F3&REV_03",
                "PCI\\VEN_8086&DEV_15F3",
            ],
            &[
                "PCI\\VEN_8086&DEV_15F3&REV_03",
                "PCI\\VEN_8086&CC_020000",
                "PCI\\CC_0200",
            ],
        );
        assert_eq!(
            queries(&pci),
            [
                "PCI\\VEN_8086&DEV_15F3&SUBSYS_00008086&REV_03",
                "PCI\\VEN_8086&DEV_15F3&SUBSYS_00008086",
                "PCI\\VEN_8086&DEV_15F3&REV_03",
                "PCI\\VEN_8086&DEV_15F3",
            ]
        );
        let usb = device(
            None,
            None,
            &["USB\\VID_046D&PID_C52B&REV_1203", "USB\\VID_046D&PID_C52B"],
            &["USB\\Class_03"],
        );
        assert_eq!(queries(&usb).len(), 2);
        assert!(
            queries(&device(
                None,
                None,
                &["ACPI\\PNP0C0A"],
                &["BTHLE\\Dev_001122334455", "PCI\\VEN_8086&CC_0200"]
            ))
            .is_empty()
        );
        let odd = device(
            None,
            None,
            &[
                "PCI\\VEN_1&DEV_2\u{7}",
                &format!("PCI\\VEN_1&DEV_{}", "A".repeat(300)),
                "pci\\ven_1&dev_2",
                "PCI\\VEN_1&DEV_2",
            ],
            &[],
        );
        assert_eq!(queries(&odd), ["pci\\ven_1&dev_2"]);
        assert_eq!(
            checked_query(&odd, "PCI\\VEN_1&DEV_2").unwrap(),
            "pci\\ven_1&dev_2"
        );
        assert!(checked_query(&odd, "PCI\\VEN_9&DEV_9").is_err());
    }

    #[test]
    fn compares_with_the_installed_version() {
        let oem = device(Some("oem12.inf"), Some("2.1.5.10"), &[], &[]);
        assert_eq!(compare(Some("2.1.5.12"), &oem), "newer");
        assert_eq!(compare(Some("2.1.5.10"), &oem), "same");
        assert_eq!(compare(Some("2.1.5.7"), &oem), "older");
        assert_eq!(compare(None, &oem), "unknown");
        assert_eq!(compare(Some("2.1.5"), &oem), "unknown");
        assert_eq!(
            compare(Some("2.1.5.12"), &device(Some("OEM12.INF"), None, &[], &[])),
            "unknown"
        );
        let inbox = device(Some("net1ix64.inf"), Some("10.0.26100.1"), &[], &[]);
        assert_eq!(compare(Some("2.1.5.12"), &inbox), "unknown");
        let moved = device(Some("oem12.inf"), Some("10.0.26100.1"), &[], &[]);
        assert_eq!(compare(Some("2.1.5.12"), &moved), "older");
    }

    #[test]
    fn validates_the_update_id_and_dates() {
        assert!(
            guid(FIRST)
                && !guid("0dd94a1b-0c59-489a-a747-60c071883f7")
                && !guid(&FIRST.replace('a', "z"))
        );
        assert_eq!(download_url("../x"), Err(BAD_ID.into()));
        assert_eq!(iso_date("3/23/2026").as_deref(), Some("2026-03-23"));
        assert_eq!(iso_date("13/1/2026"), None);
        assert_eq!(iso_date("n/a"), None);
    }

    #[test]
    #[ignore = "live read-only request to catalog.update.microsoft.com"]
    fn live_catalog_search() {
        let device = device(None, None, &["PCI\\VEN_8086&DEV_15F3"], &[]);
        let result = search(&device).unwrap();
        assert!(!result.entries.is_empty());
        let url = download_url(&result.entries[0].update_id).unwrap();
        assert!(url.starts_with("https://") && url.ends_with(".cab"));
    }
}
