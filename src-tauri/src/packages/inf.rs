use super::{MAX_ENTRIES, check_component, checked_metadata, checked_relative, extension};
use std::collections::{HashMap, HashSet};
use std::ffi::c_void;
use std::fs::File;
use std::mem::size_of;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};
use windows_sys::Win32::Devices::DeviceAndDriverInstallation::*;
use windows_sys::Win32::Foundation::{ERROR_NO_MORE_ITEMS, GetLastError, INVALID_HANDLE_VALUE};
use windows_sys::Win32::Security::Cryptography::Catalog::{
    CryptCATAdminAcquireContext2, CryptCATAdminCalcHashFromFileHandle2, CryptCATAdminReleaseContext,
};
use windows_sys::Win32::Security::WinTrust::*;
use windows_sys::Win32::System::SystemInformation::GetSystemWindowsDirectoryW;

const TRUST_E_NOSIGNATURE: i32 = 0x800B0100_u32 as i32;
const MAX_SECTIONS: u32 = 8192;
const MAX_FIELD: usize = 4096;

pub(super) struct Inf(*mut c_void);
pub(super) struct CatalogTrust(isize);

pub(super) struct Layout {
    pub catalog: Option<String>,
    /// `SourceDisksFiles` entries copied by a section Windows runs on this machine: each must be present and in the catalog.
    pub payload: Vec<PathBuf>,
    /// The other `SourceDisksFiles` entries (other architectures, other OS versions): verified when present, skipped when absent.
    pub optional: Vec<PathBuf>,
    pub ids: HashMap<String, ModelMatch>,
    pub firmware: bool,
    pub unsupported: bool,
}

pub(super) struct ModelMatch {
    pub id: String,
    pub primary_sections: Vec<String>,
    pub compatible_sections: Vec<String>,
}

impl Drop for Inf {
    fn drop(&mut self) {
        unsafe { SetupCloseInfFile(self.0) };
    }
}

impl Inf {
    pub(super) fn open(path: &Path) -> Result<Self, i32> {
        let path = wide_path(path);
        let handle =
            unsafe { SetupOpenInfFileW(path.as_ptr(), null(), INF_STYLE_WIN4, null_mut()) };
        if handle == INVALID_HANDLE_VALUE {
            Err(last_error())
        } else {
            Ok(Self(handle))
        }
    }

    pub(super) fn layout(&self) -> Result<Layout, String> {
        let (ids, roots) = self.models()?;
        let firmware = self
            .value("Version", "Class")
            .is_some_and(|value| value.eq_ignore_ascii_case("Firmware"))
            || self.value("Version", "ClassGuid").is_some_and(|id| {
                id.trim_matches(['{', '}'])
                    .eq_ignore_ascii_case("f2e7dd72-6468-4e36-b6f1-6488f42c1b52")
            })
            || ids.keys().any(|id| id.starts_with("UEFI\\RES_"));
        if firmware {
            return Ok(Layout {
                catalog: None,
                payload: Vec::new(),
                optional: Vec::new(),
                ids,
                firmware,
                unsupported: false,
            });
        }

        let catalog = self.catalog()?;
        if let Some(name) = &catalog {
            check_component(name)?;
            if !extension(Path::new(name), "cat") {
                return Err("The catalog must use the CAT extension".into());
            }
        }

        let architecture = if cfg!(target_arch = "aarch64") {
            "arm64"
        } else if cfg!(target_arch = "x86") {
            "x86"
        } else {
            "amd64"
        };
        let mut sources = HashMap::new();
        for suffix in [format!(".{architecture}"), String::new()] {
            for line in self.lines(&format!("SourceDisksFiles{suffix}"))? {
                let name = field(&line, 0).ok_or("Invalid source-file declaration")?;
                let key = name.to_uppercase();
                if sources.contains_key(&key) {
                    continue;
                }
                check_component(&name)?;
                let disk_id = field(&line, 1).ok_or("Missing INF source disk")?;
                let disk = self
                    .find(&format!("SourceDisksNames.{architecture}"), Some(&disk_id))
                    .or_else(|| self.find("SourceDisksNames", Some(&disk_id)))
                    .ok_or("Unknown INF source disk")?;
                if field(&disk, 2).is_some_and(|tag| extension(Path::new(&tag), "cab")) {
                    return Err("Nested INF source media is unsupported".into());
                }
                let mut relative = PathBuf::new();
                if let Some(disk_path) = field(&disk, 4).filter(|value| !value.is_empty()) {
                    let media = disk_path
                        .strip_prefix('\\')
                        .filter(|rest| !rest.starts_with('\\'))
                        .unwrap_or(&disk_path);
                    if !media.is_empty() {
                        relative.push(checked_relative(media.trim_end_matches(['/', '\\']))?);
                    }
                }
                if let Some(subdir) = field(&line, 2).filter(|value| !value.is_empty()) {
                    relative.push(checked_relative(subdir.trim_end_matches(['/', '\\']))?);
                }
                relative.push(name);
                if relative.as_os_str().encode_wide().count() >= 260 {
                    return Err("An INF source path is too long".into());
                }
                sources.insert(key, relative);
            }
        }

        // Only the sections Windows runs for a device install from this INF count; Win9x, IA64, other-OS and `DefaultInstall` sections
        // are ignored. For any INF the old walk (every section) flagged a superset of what this one flags, and the payload plus the
        // optional files are together every `SourceDisksFiles` entry, so the evidence of a package whose files are all present is the same.
        // shortcut: reachability comes from SetupAPI's current-OS resolution and a fixed list of DDInstall suffixes; files Windows copies
        // through other mechanisms are covered only when listed in SourceDisksFiles (optional, verified when present); switch to a SetupAPI
        // scan queue (SetupScanFileQueue) if a package is found whose staged store folder lacks a required file or holds a listed file we skip
        let reachable = self.reachable(roots)?;
        let mut unsupported = false;
        let mut includes = HashSet::new();
        let mut needs = HashSet::new();
        let mut copy_sections = HashSet::new();
        let mut copies = HashSet::new();
        for section in &reachable {
            // shortcut: CopyINF and CopyFilesOnly are refused; on the dev PC only nv_dispi.inf uses CopyINF and it is over the 1 GiB backup
            // limit; verify each CopyINF target as its own driver (own catalog, own payload) together with raising the size limit
            if ["CopyINF", "CopyFilesOnly"]
                .iter()
                .any(|key| self.find(section, Some(key)).is_some())
            {
                unsupported = true;
            }
            for value in self.values(section, "Include") {
                includes.insert(value.to_ascii_lowercase());
            }
            for value in self.values(section, "Needs") {
                needs.insert(value.to_ascii_lowercase());
            }
            for value in self.values(section, "CopyFiles") {
                if let Some(name) = value.strip_prefix('@') {
                    check_component(name)?;
                    copies.insert(name.to_uppercase());
                } else {
                    copy_sections.insert(value.to_uppercase());
                }
            }
        }
        // An include must be one of Windows' own signed INFs; a failure is "unsupported", never an error, as before.
        let mut included = Vec::new();
        for name in &includes {
            match inbox_inf(name) {
                Some(inf) => included.push(inf),
                None => unsupported = true,
            }
        }
        for name in &needs {
            // A same-named section of this INF would be merged with the included one and could copy files this walk never sees.
            if self.line_count(name) >= 0 || !included.iter().any(|inf| inf.line_count(name) >= 0) {
                unsupported = true;
            }
        }
        for section in copy_sections {
            if self.line_count(&section) < 0 {
                unsupported = true;
            }
            for line in self.lines(&section)? {
                if let Some(name) = field(&line, 2)
                    .filter(|s| !s.is_empty())
                    .or_else(|| field(&line, 1))
                {
                    check_component(&name)?;
                    copies.insert(name.to_uppercase());
                }
            }
        }
        unsupported |= copies.iter().any(|name| !sources.contains_key(name));

        let mut seen = HashSet::new();
        let (payload, optional): (Vec<_>, Vec<_>) = sources
            .into_iter()
            .partition(|(key, _)| copies.contains(key));
        let mut unique = |list: Vec<(String, PathBuf)>| {
            let mut list: Vec<_> = list
                .into_iter()
                .map(|(_, value)| value)
                .filter(|value| seen.insert(value.to_string_lossy().to_lowercase()))
                .collect();
            list.sort();
            list
        };
        let payload = unique(payload);
        let optional = unique(optional);
        Ok(Layout {
            catalog,
            payload,
            optional,
            ids,
            firmware,
            unsupported,
        })
    }

    /// The install sections of this platform plus the sections Windows appends to them, in the order found.
    fn reachable(&self, roots: Vec<String>) -> Result<Vec<String>, String> {
        const SUFFIXES: [&str; 8] = [
            "CoInstallers",
            "HW",
            "Services",
            "Interfaces",
            "Wdf",
            "Components",
            "Software",
            "Filters",
        ];
        let mut roots = roots;
        if let Ok(class) = self.install_section("ClassInstall32") {
            roots.push(class);
        }
        let mut seen = HashSet::new();
        let mut reachable = Vec::new();
        for root in roots {
            let suffixed = SUFFIXES.iter().map(|suffix| format!("{root}.{suffix}"));
            for name in std::iter::once(root.clone()).chain(suffixed) {
                if self.line_count(&name) < 0 || !seen.insert(name.to_uppercase()) {
                    continue;
                }
                if name.to_ascii_lowercase().ends_with(".interfaces") {
                    for line in self.key_lines(&name, "AddInterface") {
                        if let Some(interface) = field(&line, 3).filter(|value| !value.is_empty())
                            && seen.insert(interface.to_uppercase())
                        {
                            reachable.push(interface);
                        }
                    }
                }
                reachable.push(name);
                if reachable.len() > MAX_ENTRIES {
                    return Err("The INF declares too many install sections".into());
                }
            }
        }
        Ok(reachable)
    }

    /// Every `key` line of the section (not just the first), without parsing them.
    fn key_lines(&self, section: &str, key: &str) -> Vec<INFCONTEXT> {
        let section = wide(section);
        let key = wide(key);
        let mut lines = Vec::new();
        let mut current = INFCONTEXT::default();
        let mut found =
            unsafe { SetupFindFirstLineW(self.0, section.as_ptr(), key.as_ptr(), &mut current) }
                != 0;
        while found && lines.len() <= MAX_ENTRIES {
            lines.push(current);
            let mut next = INFCONTEXT::default();
            found = unsafe { SetupFindNextMatchLineW(&current, key.as_ptr(), &mut next) } != 0;
            current = next;
        }
        lines
    }

    /// All non-empty values of all fields after the key, over every `key` line.
    fn values(&self, section: &str, key: &str) -> Vec<String> {
        self.key_lines(section, key)
            .iter()
            .flat_map(|line| (1..=fields(line)).filter_map(|index| field(line, index)))
            .filter(|value| !value.is_empty())
            .collect()
    }

    /// Number of lines of a section; negative when the section is not defined (an empty defined section gives 0).
    fn line_count(&self, section: &str) -> i32 {
        let section = wide(section);
        unsafe { SetupGetLineCountW(self.0, section.as_ptr()) }
    }

    pub(super) fn install_section(&self, name: &str) -> Result<String, String> {
        let name = wide(name);
        let mut section = [0u16; 256];
        let status = unsafe {
            SetupDiGetActualSectionToInstallW(
                self.0,
                name.as_ptr(),
                section.as_mut_ptr(),
                section.len() as u32,
                null_mut(),
                null_mut(),
            )
        };
        if status == 0 {
            return Err("Windows could not resolve the INF install section".into());
        }
        let section = string(&section);
        if section.is_empty() {
            return Err("Windows returned an empty INF install section".into());
        }
        Ok(section)
    }

    fn models(&self) -> Result<(HashMap<String, ModelMatch>, Vec<String>), String> {
        let mut ids = HashMap::new();
        let mut visited = HashSet::new();
        let mut sections = HashMap::<String, String>::new();
        for context in self.lines("Manufacturer")? {
            let mut section = [0; 256];
            let found = unsafe {
                SetupDiGetActualModelsSectionW(
                    &context,
                    null(),
                    section.as_mut_ptr(),
                    section.len() as u32,
                    null_mut(),
                    null(),
                )
            };
            if found == 0 {
                continue;
            }
            let section = string(&section);
            if !visited.insert(section.to_uppercase()) {
                continue;
            }
            for model in self.lines(&section)? {
                if fields(&model) < 2 {
                    continue;
                }
                let name = field(&model, 1)
                    .filter(|value| !value.is_empty())
                    .ok_or("INF model has no install section")?;
                let install = match sections.entry(name.to_ascii_uppercase()) {
                    std::collections::hash_map::Entry::Occupied(entry) => entry.into_mut(),
                    std::collections::hash_map::Entry::Vacant(entry) => {
                        entry.insert(self.install_section(&name)?)
                    }
                };
                for index in 2..=fields(&model) {
                    if let Some(id) = field(&model, index).filter(|id| !id.is_empty()) {
                        let evidence =
                            ids.entry(id.to_ascii_uppercase())
                                .or_insert_with(|| ModelMatch {
                                    id,
                                    primary_sections: Vec::new(),
                                    compatible_sections: Vec::new(),
                                });
                        let relevant = if index == 2 {
                            &mut evidence.primary_sections
                        } else {
                            &mut evidence.compatible_sections
                        };
                        if !relevant
                            .iter()
                            .any(|section| section.eq_ignore_ascii_case(install))
                        {
                            relevant.push(install.clone());
                        }
                        if ids.len() > MAX_ENTRIES {
                            return Err("The INF declares too many hardware IDs".into());
                        }
                    }
                }
            }
        }
        Ok((ids, sections.into_values().collect()))
    }

    fn catalog(&self) -> Result<Option<String>, String> {
        let mut needed = 0;
        unsafe {
            SetupGetInfInformationW(self.0, INFINFO_INF_SPEC_IS_HINF, null_mut(), 0, &mut needed)
        };
        if needed == 0 || needed > 65_536 {
            return Err("Could not read INF version information".into());
        }
        let mut information = vec![0u32; (needed as usize).div_ceil(size_of::<u32>())];
        let pointer = information.as_mut_ptr().cast();
        let ok = unsafe {
            SetupGetInfInformationW(
                self.0,
                INFINFO_INF_SPEC_IS_HINF,
                pointer,
                needed,
                null_mut(),
            )
        };
        if ok == 0 {
            return Err(format!(
                "Could not read INF version information ({})",
                last_error()
            ));
        }
        let mut original = SP_ORIGINAL_FILE_INFO_W {
            cbSize: size_of::<SP_ORIGINAL_FILE_INFO_W>() as u32,
            ..Default::default()
        };
        let ok =
            unsafe { SetupQueryInfOriginalFileInformationW(pointer, 0, null(), &mut original) };
        if ok == 0 {
            return Err(format!(
                "Could not read INF catalog information ({})",
                last_error()
            ));
        }
        let name = string(&{ original.OriginalCatalogName });
        Ok((!name.trim().is_empty()).then_some(name))
    }

    fn sections(&self) -> Result<Vec<String>, String> {
        let mut sections = Vec::new();
        for index in 0..MAX_SECTIONS {
            let mut section = [0; 256];
            let ok = unsafe {
                SetupEnumInfSectionsW(
                    self.0,
                    index,
                    section.as_mut_ptr(),
                    section.len() as u32,
                    null_mut(),
                )
            };
            if ok == 0 {
                if unsafe { GetLastError() } == ERROR_NO_MORE_ITEMS {
                    return Ok(sections);
                }
                return Err(format!(
                    "Could not enumerate INF sections ({})",
                    last_error()
                ));
            }
            sections.push(string(&section));
        }
        Err("Too many INF sections".into())
    }

    fn lines(&self, section: &str) -> Result<Vec<INFCONTEXT>, String> {
        let Some(mut current) = self.find(section, None) else {
            return Ok(Vec::new());
        };
        let mut lines = Vec::new();
        loop {
            lines.push(current);
            if lines.len() > MAX_ENTRIES {
                return Err("Too many INF lines".into());
            }
            let mut next = INFCONTEXT::default();
            if unsafe { SetupFindNextLine(&current, &mut next) } == 0 {
                return Ok(lines);
            }
            current = next;
        }
    }

    pub(super) fn package_driver_version(&self) -> Result<Option<String>, String> {
        for section in self.sections()? {
            if !section.eq_ignore_ascii_case("Version")
                && self.value(&section, "DriverVer").is_some()
            {
                // A per-install section may set a different version for a specific device.
                return Ok(None);
            }
        }
        Ok(self
            .find("Version", Some("DriverVer"))
            .and_then(|line| field(&line, 2)))
    }

    pub(super) fn value(&self, section: &str, key: &str) -> Option<String> {
        self.find(section, Some(key))
            .and_then(|context| field(&context, 1))
    }

    fn find(&self, section: &str, key: Option<&str>) -> Option<INFCONTEXT> {
        let section = wide(section);
        let key = key.map(wide);
        let key = key.as_ref().map_or(null(), |key| key.as_ptr());
        let mut context = INFCONTEXT::default();
        (unsafe { SetupFindFirstLineW(self.0, section.as_ptr(), key, &mut context) } != 0)
            .then_some(context)
    }
}

/// The Windows-signed INF `<windir>\INF\<name>` (inbox score), or None for anything else: another folder, an OEM name, a link, a
/// third-party or unsigned file.
fn inbox_inf(name: &str) -> Option<Inf> {
    if check_component(name).is_err()
        || !extension(Path::new(name), "inf")
        || crate::installation::is_oem_inf(name)
    {
        return None;
    }
    let mut root = [0u16; 260];
    let length = unsafe { GetSystemWindowsDirectoryW(root.as_mut_ptr(), root.len() as u32) };
    if length == 0 || length as usize >= root.len() {
        return None;
    }
    let path = PathBuf::from(String::from_utf16(&root[..length as usize]).ok()?)
        .join("INF")
        .join(name);
    if !checked_metadata(&path).ok()??.is_file() {
        return None;
    }
    let wide = wide_path(&path);
    let mut signer = SP_INF_SIGNER_INFO_V2_W {
        cbSize: size_of::<SP_INF_SIGNER_INFO_V2_W>() as u32,
        ..Default::default()
    };
    if unsafe { SetupVerifyInfFileW(wide.as_ptr(), null(), &mut signer) } == 0
        || signer.SignerScore != SIGNERSCORE_INBOX
    {
        return None;
    }
    Inf::open(&path).ok()
}

pub(super) fn verify_inf(inf: &Path, expected: &Path) -> Result<(), i32> {
    let inf = wide_path(inf);
    let mut signer = SP_INF_SIGNER_INFO_V2_W {
        cbSize: size_of::<SP_INF_SIGNER_INFO_V2_W>() as u32,
        ..Default::default()
    };
    if unsafe { SetupVerifyInfFileW(inf.as_ptr(), null(), &mut signer) } == 0 {
        return Err(last_error());
    }
    let returned = string(&{ signer.CatalogFile });
    let returned = Path::new(&returned)
        .file_name()
        .and_then(|file| file.to_str());
    if returned
        .zip(expected.file_name().and_then(|file| file.to_str()))
        .is_some_and(|(found, expected)| found.eq_ignore_ascii_case(expected))
    {
        Ok(())
    } else {
        Err(TRUST_E_NOSIGNATURE)
    }
}

impl CatalogTrust {
    pub(super) fn new() -> Result<Self, i32> {
        let mut context = 0;
        let algorithm = wide("SHA256");
        if unsafe {
            CryptCATAdminAcquireContext2(
                &mut context,
                &DRIVER_ACTION_VERIFY,
                algorithm.as_ptr(),
                null(),
                0,
            )
        } == 0
        {
            return Err(last_error());
        }
        Ok(Self(context))
    }

    pub(super) fn verify_member(&self, catalog: &Path, member: &Path) -> Result<(), i32> {
        let file =
            File::open(member).map_err(|err| err.raw_os_error().unwrap_or(TRUST_E_NOSIGNATURE))?;
        let handle = file.as_raw_handle();
        let mut hash = [0u8; 32];
        let mut length = hash.len() as u32;
        if unsafe {
            CryptCATAdminCalcHashFromFileHandle2(self.0, handle, &mut length, hash.as_mut_ptr(), 0)
        } == 0
            || length != hash.len() as u32
        {
            return Err(last_error());
        }
        let member_tag = wide(&hex::encode_upper(hash));
        let member = wide_path(member);
        let catalog = wide_path(catalog);
        let mut catalog = WINTRUST_CATALOG_INFO {
            cbStruct: size_of::<WINTRUST_CATALOG_INFO>() as u32,
            pcwszCatalogFilePath: catalog.as_ptr(),
            pcwszMemberTag: member_tag.as_ptr(),
            pcwszMemberFilePath: member.as_ptr(),
            hMemberFile: handle,
            hCatAdmin: self.0,
            ..Default::default()
        };
        let mut trust = WINTRUST_DATA {
            cbStruct: size_of::<WINTRUST_DATA>() as u32,
            dwUIChoice: WTD_UI_NONE,
            dwUnionChoice: WTD_CHOICE_CATALOG,
            Anonymous: WINTRUST_DATA_0 {
                pCatalog: &mut catalog,
            },
            dwStateAction: WTD_STATEACTION_VERIFY,
            dwProvFlags: WTD_REVOCATION_CHECK_CHAIN_EXCLUDE_ROOT | WTD_DISABLE_MD2_MD4,
            ..Default::default()
        };
        let mut action = DRIVER_ACTION_VERIFY;
        let data = (&mut trust as *mut WINTRUST_DATA).cast();
        let status = unsafe { WinVerifyTrust(INVALID_HANDLE_VALUE, &mut action, data) };
        trust.dwStateAction = WTD_STATEACTION_CLOSE;
        unsafe {
            WinVerifyTrust(
                INVALID_HANDLE_VALUE,
                &mut action,
                (&mut trust as *mut WINTRUST_DATA).cast(),
            )
        };
        drop(file);
        if status == 0 { Ok(()) } else { Err(status) }
    }
}

impl Drop for CatalogTrust {
    fn drop(&mut self) {
        unsafe { CryptCATAdminReleaseContext(self.0, 0) };
    }
}

fn fields(context: &INFCONTEXT) -> u32 {
    unsafe { SetupGetFieldCount(context) }.min(MAX_FIELD as u32)
}

fn field(context: &INFCONTEXT, index: u32) -> Option<String> {
    let mut needed = 0;
    unsafe { SetupGetStringFieldW(context, index, null_mut(), 0, &mut needed) };
    if needed == 0 || needed as usize > MAX_FIELD {
        return None;
    }
    let mut value = vec![0u16; needed as usize];
    if unsafe { SetupGetStringFieldW(context, index, value.as_mut_ptr(), needed, null_mut()) } == 0
    {
        None
    } else {
        Some(string(&value))
    }
}

fn string(value: &[u16]) -> String {
    let end = value
        .iter()
        .position(|&unit| unit == 0)
        .unwrap_or(value.len());
    String::from_utf16_lossy(&value[..end])
}

fn wide(value: &str) -> Vec<u16> {
    value.encode_utf16().chain([0]).collect()
}

pub(super) fn wide_path(path: &Path) -> Vec<u16> {
    let Some(value) = path.to_str() else {
        return path.as_os_str().encode_wide().chain([0]).collect();
    };
    if let Some(unc) = value.strip_prefix(r"\\?\UNC\") {
        return wide(&format!(r"\\{unc}"));
    }
    wide(value.strip_prefix(r"\\?\").unwrap_or(value))
}

fn last_error() -> i32 {
    let status = unsafe { GetLastError() } as i32;
    if status == 0 {
        TRUST_E_NOSIGNATURE
    } else {
        status
    }
}

// The fixtures are trimmed excerpts of real signed INFs and decorate their models with `NTamd64`.
#[cfg(all(test, target_arch = "x86_64"))]
mod tests {
    use super::*;

    const INCLUDE_NEEDS: &str = include_str!("../../fixtures/inf/include-needs.inf");
    const EMPTY_COPY: &str = include_str!("../../fixtures/inf/empty-copy-section.inf");
    const OTHER_PLATFORMS: &str = include_str!("../../fixtures/inf/other-platforms.inf");

    /// Writes `text` to a temporary INF and returns its layout (a layout error fails the test: nothing here may be an `Err`).
    fn layout_of(text: &str) -> Layout {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("fixture.inf");
        std::fs::write(&path, text.replace("\r\n", "\n")).unwrap();
        Inf::open(&path).unwrap().layout().unwrap()
    }

    /// `base` with `from` replaced by `to`; the pattern must exist so a variant never silently equals the base.
    fn variant(base: &str, from: &str, to: &str) -> String {
        let base = base.replace("\r\n", "\n");
        assert!(base.contains(from), "pattern missing: {from}");
        base.replace(from, to)
    }

    fn names(list: &[PathBuf]) -> Vec<String> {
        let mut names: Vec<_> = list
            .iter()
            .map(|path| path.to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn include_of_inbox_infs_with_their_sections_is_supported() {
        let layout = layout_of(INCLUDE_NEEDS);
        assert!(!layout.unsupported);
        assert_eq!(names(&layout.payload), ["SteamStreamingSpeakers.sys"]);
        assert!(layout.optional.is_empty());
    }

    #[test]
    fn include_must_name_a_signed_inbox_inf() {
        let include = "Include=ks.inf,wdmaudio.inf";
        for bad in [
            "Include=oem0.inf,wdmaudio.inf",
            "Include=driverupdater-missing.inf,wdmaudio.inf",
            "Include=..\\ks.inf,wdmaudio.inf",
            "Include=ks.txt,wdmaudio.inf",
        ] {
            assert!(
                layout_of(&variant(INCLUDE_NEEDS, include, bad)).unsupported,
                "{bad}"
            );
        }
        let by_string =
            variant(INCLUDE_NEEDS, include, "Include=%KsInf%,wdmaudio.inf") + "KsInf=\"ks.inf\"\n";
        assert!(!layout_of(&by_string).unsupported);
    }

    #[test]
    fn needs_must_name_a_section_of_an_included_inf() {
        let needs = "Needs=KS.Registration, WDMAUDIO.Registration";
        let unknown = variant(INCLUDE_NEEDS, needs, "Needs=KS.NoSuchSection");
        assert!(layout_of(&unknown).unsupported);
        let no_include = variant(INCLUDE_NEEDS, "Include=ks.inf,wdmaudio.inf\n", "");
        assert!(layout_of(&no_include).unsupported);
        // A same-named section of the INF itself would be merged with the included one and could copy files nobody checks.
        let own = INCLUDE_NEEDS.replace("\r\n", "\n")
            + "\n[KS.Registration]\nCopyFiles=SteamStreamingSpeakers.CopyList\n";
        assert!(layout_of(&own).unsupported);

        let pair = |include: &str| {
            variant(
                INCLUDE_NEEDS,
                "[SteamStreamingSpeakers.NT.Services]\n",
                &format!(
                    "[SteamStreamingSpeakers.NT.HW]\nInclude={include}\nNeeds=KS.Registration\n\n[SteamStreamingSpeakers.NT.Services]\nInclude={include}\nNeeds=KS.Registration\n"
                ),
            )
        };
        assert!(!layout_of(&pair("ks.inf")).unsupported);
        assert!(layout_of(&pair("oem0.inf")).unsupported);
    }

    #[test]
    fn empty_copy_section_is_harmless_but_an_undefined_one_is_not() {
        let layout = layout_of(EMPTY_COPY);
        assert!(!layout.unsupported);
        assert_eq!(names(&layout.payload), ["amdfendr.sys", "amdfendrmgr.sys"]);
        let undefined = variant(
            EMPTY_COPY,
            "CopyFiles=AMDFENDR_INSTALL_CoInstaller_CopyFiles",
            "CopyFiles=AMDFENDR_INSTALL_CoInstaller_Missing",
        );
        assert!(layout_of(&undefined).unsupported);
    }

    #[test]
    fn only_sections_for_this_platform_are_checked() {
        let layout = layout_of(OTHER_PLATFORMS);
        assert!(!layout.unsupported);
        assert_eq!(
            names(&layout.payload),
            [
                "CH341PORTSA64.DLL",
                "CH341PT.DLL",
                "CH341PTA64.DLL",
                "CH341S64.SYS"
            ]
        );
        assert_eq!(
            names(&layout.optional),
            ["CH341M64.SYS", "CH341PORTS.DLL", "CH341SER.SYS"]
        );
        let win9x = variant(
            OTHER_PLATFORMS,
            "[CH341S98_Install]\n",
            "[CH341S98_Install]\nCopyINF=x.inf\n",
        );
        assert!(!layout_of(&win9x).unsupported);
        let this = variant(
            OTHER_PLATFORMS,
            "[CH341SER_Inst.NTamd64]\n",
            "[CH341SER_Inst.NTamd64]\nCopyINF=x.inf\n",
        );
        assert!(layout_of(&this).unsupported);
    }

    #[test]
    fn a_reachable_copy_must_be_listed_in_source_disks_files() {
        let unlisted = variant(OTHER_PLATFORMS, "CH341S64.SYS  = 1\n", "");
        assert!(layout_of(&unlisted).unsupported);
    }

    #[test]
    fn interface_and_class_install_sections_are_reachable() {
        for at in ["[SteamStreamingSpeakers.I.Wave]\n", "[ClassInstall32]\n"] {
            // The class section does not exist in the fixture: add it, so the replacement finds its anchor.
            let base = if at.starts_with("[Class") {
                INCLUDE_NEEDS.replace("\r\n", "\n") + "\n[ClassInstall32]\n"
            } else {
                INCLUDE_NEEDS.replace("\r\n", "\n")
            };
            let build = |listed: bool| {
                let mut text = variant(&base, at, &format!("{at}CopyFiles=Extra.CopyList\n"))
                    + "\n[Extra.CopyList]\nextra.sys\n";
                if listed {
                    text = variant(
                        &text,
                        "SteamStreamingSpeakers.sys=222\n",
                        "SteamStreamingSpeakers.sys=222\nextra.sys=222\n",
                    );
                }
                text
            };
            assert!(layout_of(&build(false)).unsupported, "{at}");
            let layout = layout_of(&build(true));
            assert!(!layout.unsupported, "{at}");
            assert!(
                names(&layout.payload).contains(&"extra.sys".to_string()),
                "{at}"
            );
        }

        // An AddInterface line without a third field and a missing ClassInstall32 are skipped, not errors.
        let no_field = variant(
            INCLUDE_NEEDS,
            "AddInterface=%KSCATEGORY_AUDIO%,%KSNAME_Wave%,SteamStreamingSpeakers.I.Wave",
            "AddInterface=%KSCATEGORY_AUDIO%,%KSNAME_Wave%",
        );
        assert!(!layout_of(&no_field).unsupported);
    }
}
