use super::{
    MAX_ENTRIES, MAX_EXTRACTED, MAX_PACKAGE, check_cancel, checked_relative, error, extension,
};
use std::collections::{HashMap, HashSet};
use std::ffi::c_void;
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::os::windows::ffi::OsStrExt;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use windows_sys::Win32::Devices::DeviceAndDriverInstallation::{
    FILE_IN_CABINET_INFO_W, FILEOP_ABORT, FILEOP_DOIT, FILEPATHS_W, SPFILENOTIFY_FILEEXTRACTED,
    SPFILENOTIFY_FILEINCABINET, SPFILENOTIFY_NEEDNEWCABINET, SetupIterateCabinetW,
};
use windows_sys::Win32::Foundation::ERROR_INVALID_DATA;

pub(super) fn kind(prefix: &[u8; 4]) -> Option<&'static str> {
    match prefix {
        b"MSCF" => Some("cab"),
        b"PK\x03\x04" | b"PK\x05\x06" => Some("zip"),
        _ => None,
    }
}

pub(super) fn extract(
    path: &Path,
    root: &Path,
    cancel: &AtomicBool,
) -> Result<Vec<PathBuf>, String> {
    let mut input = BufReader::new(File::open(path).map_err(error)?);
    let mut signature = [0; 4];
    input.read_exact(&mut signature).map_err(error)?;
    input.rewind().map_err(error)?;
    let mut paths = Paths::default();
    match kind(&signature) {
        Some("zip") => extract_zip(input, root, &mut paths, cancel)?,
        Some("cab") => extract_cab(path, input, root, &mut paths, cancel)?,
        _ => return Err("The package is not a ZIP or CAB archive".into()),
    };
    Ok(paths.infs)
}

fn extract_zip(
    mut input: BufReader<File>,
    root: &Path,
    paths: &mut Paths,
    cancel: &AtomicBool,
) -> Result<(), String> {
    check_zip_directory(&mut input)?;
    let mut zip = zip::ZipArchive::new(input).map_err(error)?;
    if zip.metadata().has_duplicate_names() {
        return Err("Duplicate ZIP entry".into());
    }
    if zip.len() > MAX_ENTRIES {
        return Err("Too many ZIP entries".into());
    }
    let mut entries = Vec::with_capacity(zip.len());
    for index in 0..zip.len() {
        check_cancel(cancel)?;
        let item = zip.by_index_raw(index).map_err(error)?;
        let mode = item.unix_mode().unwrap_or_default() & 0xf000;
        if item.is_symlink()
            || item.external_attributes() & 0x400 != 0
            || !matches!(mode, 0 | 0x8000 | 0x4000)
        {
            return Err("The archive contains a link or special file".into());
        }
        let entry_name = item.name().map_err(error)?;
        let suffix = entry_name.ends_with(['/', '\\']);
        let directory = item.is_dir() || suffix || mode == 0x4000;
        let name = if suffix {
            &entry_name[..entry_name.len() - 1]
        } else {
            &entry_name
        };
        if directory && (item.size() != 0 || mode == 0x8000) {
            return Err("Invalid ZIP directory entry".into());
        }
        let target = paths.add(root, name, directory, item.size())?;
        entries.push((target, directory));
    }
    for (index, (target, directory)) in entries.into_iter().enumerate() {
        check_cancel(cancel)?;
        if directory {
            fs::create_dir_all(target).map_err(error)?;
        } else {
            let mut item = zip.by_index(index).map_err(error)?;
            let size = item.size();
            extract_file(&mut item, &target, size, cancel)?;
        }
    }
    Ok(())
}

fn check_zip_directory(input: &mut BufReader<File>) -> Result<(), String> {
    const END_SIZE: usize = 22;
    const LOCATOR_SIZE: u64 = 20;
    const DIRECTORY_LIMIT: u64 = 32 * 1024 * 1024;
    let size = input.get_ref().metadata().map_err(error)?.len();
    let tail_size = size.min((END_SIZE + u16::MAX as usize) as u64) as usize;
    let tail_start = size - tail_size as u64;
    let mut tail = vec![0; tail_size];
    input.seek(SeekFrom::Start(tail_start)).map_err(error)?;
    input.read_exact(&mut tail).map_err(error)?;
    let (index, record) = tail
        .windows(END_SIZE)
        .enumerate()
        .rev()
        .find(|(_, record)| record.starts_with(b"PK\x05\x06"))
        .ok_or("Missing ZIP end-of-directory record")?;
    if u16_at(record, 20) as usize != tail_size - index - END_SIZE {
        return Err("Invalid ZIP comment length".into());
    }
    let disk = u32_at(record, 4);
    if disk != 0 && disk != u32::MAX {
        return Err("Multi-volume ZIP archives are unsupported".into());
    }
    let end = tail_start + index as u64;
    let mut count = u16_at(record, 10) as u64;
    let mut offset = u32_at(record, 16) as u64;
    if count == u16::MAX as u64 || offset == u32::MAX as u64 || disk == u32::MAX {
        let locator_offset = end
            .checked_sub(LOCATOR_SIZE)
            .ok_or("Missing ZIP64 locator")?;
        let mut locator = [0; LOCATOR_SIZE as usize];
        input.seek(SeekFrom::Start(locator_offset)).map_err(error)?;
        input.read_exact(&mut locator).map_err(error)?;
        let zip64_offset = u64_at(&locator, 8);
        if !locator.starts_with(b"PK\x06\x07")
            || u32_at(&locator, 4) != 0
            || u32_at(&locator, 16) != 1
            || locator_offset
                .checked_sub(zip64_offset)
                .is_none_or(|span| span < 56)
        {
            return Err("Invalid ZIP64 locator".into());
        }
        let mut zip64 = [0; 56];
        input.seek(SeekFrom::Start(zip64_offset)).map_err(error)?;
        input.read_exact(&mut zip64).map_err(error)?;
        if !zip64.starts_with(b"PK\x06\x06") || u64_at(&zip64, 16) != 0 {
            return Err("Invalid ZIP64 directory record".into());
        }
        count = u64_at(&zip64, 32);
        offset = u64_at(&zip64, 48);
    }
    if count > MAX_ENTRIES as u64
        || end
            .checked_sub(offset)
            .is_none_or(|span| span > DIRECTORY_LIMIT)
    {
        return Err("ZIP central directory exceeds the configured limits".into());
    }
    input.rewind().map_err(error)
}

fn u16_at(bytes: &[u8], offset: usize) -> u16 {
    u16::from_le_bytes(bytes[offset..][..2].try_into().unwrap())
}

fn u32_at(bytes: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes(bytes[offset..][..4].try_into().unwrap())
}

fn u64_at(bytes: &[u8], offset: usize) -> u64 {
    u64::from_le_bytes(bytes[offset..][..8].try_into().unwrap())
}

fn extract_cab(
    source: &Path,
    mut input: BufReader<File>,
    root: &Path,
    paths: &mut Paths,
    cancel: &AtomicBool,
) -> Result<(), String> {
    let file_len = input.get_ref().metadata().map_err(error)?.len();
    let mut header = [0; 36];
    input.read_exact(&mut header).map_err(error)?;
    let length = u32::from_le_bytes(header[8..12].try_into().unwrap()) as u64;
    let file_table = u32::from_le_bytes(header[16..20].try_into().unwrap()) as u64;
    let count = u16::from_le_bytes([header[28], header[29]]) as usize;
    let flags = u16::from_le_bytes([header[30], header[31]]);
    if length > file_len
        || file_table < 36
        || file_table > length
        || flags & 3 != 0
        || count > MAX_ENTRIES
    {
        return Err("Invalid CAB header, multi-volume CAB or too many entries".into());
    }
    input.seek(SeekFrom::Start(file_table)).map_err(error)?;
    // Bound names and reject unsafe attributes before the CAB reader loads its directory.
    for _ in 0..count {
        check_cancel(cancel)?;
        let mut entry = [0; 16];
        input.read_exact(&mut entry).map_err(error)?;
        let attributes = u16::from_le_bytes([entry[14], entry[15]]);
        if attributes & (0x400 | 0x10) != 0 {
            return Err("The CAB contains a link or special file".into());
        }
        let mut name = Vec::with_capacity(256);
        (&mut input)
            .take(256)
            .read_until(0, &mut name)
            .map_err(error)?;
        if name.last() != Some(&0) || input.stream_position().map_err(error)? > length {
            return Err("Invalid CAB file name".into());
        }
    }
    let staging = tempfile::Builder::new()
        .prefix("cab-")
        .tempdir_in(root)
        .map_err(error)?;
    let temporary = staging.path().join("entry.tmp");
    let temporary_wide = super::inf::wide_path(&temporary);
    let source_wide = super::inf::wide_path(source);
    if temporary_wide.len() > 260 || source_wide.len() > 260 {
        return Err("CAB work path exceeds the Windows SetupAPI path limit".into());
    }

    let mut state = CabinetState {
        root,
        paths,
        cancel,
        temporary,
        temporary_wide,
        expected_count: count,
        extracted_count: 0,
        pending: None,
        failure: None,
    };
    // SetupAPI invokes the callback synchronously while state and both paths are alive.
    let status = unsafe {
        SetupIterateCabinetW(
            source_wide.as_ptr(),
            0,
            Some(cabinet_callback),
            (&mut state as *mut CabinetState).cast(),
        )
    };
    let native_error = (status == 0).then(io::Error::last_os_error);
    if let Ok(Some(metadata)) = super::checked_metadata(&state.temporary) {
        let _ = make_writable(&state.temporary, metadata.permissions());
    }
    if let Some(failure) = state.failure {
        return Err(failure);
    }
    check_cancel(cancel)?;
    if let Some(native_error) = native_error {
        return Err(error(native_error));
    }
    if state.extracted_count != count || state.pending.is_some() {
        return Err("CAB file count did not match the header".into());
    }
    Ok(())
}

struct CabinetState<'a> {
    root: &'a Path,
    paths: &'a mut Paths,
    cancel: &'a AtomicBool,
    temporary: PathBuf,
    temporary_wide: Vec<u16>,
    expected_count: usize,
    extracted_count: usize,
    pending: Option<(PathBuf, u64)>,
    failure: Option<String>,
}

unsafe extern "system" fn cabinet_callback(
    context: *const c_void,
    notification: u32,
    parameter: usize,
    _reserved: usize,
) -> u32 {
    let state = unsafe { &mut *context.cast_mut().cast::<CabinetState>() };
    let abort = if notification == SPFILENOTIFY_FILEINCABINET {
        FILEOP_ABORT
    } else {
        ERROR_INVALID_DATA
    };
    if state.failure.is_some() {
        return abort;
    }
    // Rust unwinding cannot cross the SetupAPI callback boundary.
    let result = catch_unwind(AssertUnwindSafe(|| state.notify(notification, parameter)))
        .unwrap_or_else(|_| Err("CAB extraction callback failed".into()));
    match result {
        Ok(response) => response,
        Err(failure) => {
            state.failure = Some(failure);
            abort
        }
    }
}

impl CabinetState<'_> {
    fn notify(&mut self, notification: u32, parameter: usize) -> Result<u32, String> {
        check_cancel(self.cancel)?;
        match notification {
            SPFILENOTIFY_NEEDNEWCABINET => Err("Multi-volume CAB archives are unsupported".into()),
            SPFILENOTIFY_FILEINCABINET => {
                if self.pending.is_some()
                    || self.extracted_count >= self.expected_count
                    || parameter == 0
                {
                    return Err("CAB file count did not match the header".into());
                }
                let entry = parameter as *mut FILE_IN_CABINET_INFO_W;
                let entry_value = unsafe { entry.read_unaligned() };
                if entry_value.DosAttribs & (0x400 | 0x10) != 0 {
                    return Err("The CAB contains a link or special file".into());
                }
                let name = read_cab_wide(entry_value.NameInCabinet)?;
                let size = u64::from(entry_value.FileSize);
                let target = self.paths.add(self.root, &name, false, size)?;
                self.pending = Some((target, size));
                unsafe {
                    std::ptr::copy_nonoverlapping(
                        self.temporary_wide.as_ptr(),
                        std::ptr::addr_of_mut!((*entry).FullTargetName).cast::<u16>(),
                        self.temporary_wide.len(),
                    );
                }
                Ok(FILEOP_DOIT)
            }
            SPFILENOTIFY_FILEEXTRACTED => {
                if parameter == 0 {
                    return Err("SetupAPI did not return extracted CAB file information".into());
                }
                let paths = unsafe { (parameter as *const FILEPATHS_W).read_unaligned() };
                if paths.Win32Error != 0 {
                    return Err(error(io::Error::from_raw_os_error(paths.Win32Error as i32)));
                }
                let (target, size) = self
                    .pending
                    .take()
                    .ok_or("Unexpected extracted CAB entry")?;
                let returned = read_cab_wide(paths.Target)?;
                if !returned
                    .encode_utf16()
                    .chain([0])
                    .eq(self.temporary_wide.iter().copied())
                {
                    return Err("SetupAPI returned an unexpected CAB output path".into());
                }
                let metadata = super::checked_metadata(&self.temporary)?
                    .ok_or("CAB output file is missing")?;
                if !metadata.is_file() || metadata.len() != size {
                    return Err("CAB output length did not match the header".into());
                }
                let mut input = File::open(&self.temporary).map_err(error)?;
                extract_file(&mut input, &target, size, self.cancel)?;
                drop(input);
                make_writable(&self.temporary, metadata.permissions())?;
                fs::remove_file(&self.temporary).map_err(error)?;
                self.extracted_count += 1;
                Ok(0)
            }
            _ => Ok(0),
        }
    }
}

fn read_cab_wide(pointer: *const u16) -> Result<String, String> {
    if pointer.is_null() {
        return Err("SetupAPI returned an empty CAB path".into());
    }
    let mut units = Vec::with_capacity(260);
    for index in 0..260 {
        let unit = unsafe { pointer.add(index).read_unaligned() };
        if unit == 0 {
            return String::from_utf16(&units).map_err(error);
        }
        units.push(unit);
    }
    Err("SetupAPI returned a long CAB path".into())
}
// Windows-only app: this clears the read-only attribute, the Unix world-writable concern does not apply.
#[allow(clippy::permissions_set_readonly_false)]
fn make_writable(path: &Path, mut permissions: fs::Permissions) -> Result<(), String> {
    if permissions.readonly() {
        permissions.set_readonly(false);
        fs::set_permissions(path, permissions).map_err(error)?;
    }
    Ok(())
}

fn extract_file(
    input: &mut impl Read,
    target: &Path,
    size: u64,
    cancel: &AtomicBool,
) -> Result<(), String> {
    fs::create_dir_all(target.parent().ok_or("Invalid archive path")?).map_err(error)?;
    let mut output = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(target)
        .map_err(error)?;
    let mut buffer = vec![0; 128 * 1024];
    let mut remaining = size;
    while remaining != 0 {
        check_cancel(cancel)?;
        let limit = remaining.min(buffer.len() as u64) as usize;
        let read = input.read(&mut buffer[..limit]).map_err(error)?;
        if read == 0 {
            return Err("An archive entry is incomplete".into());
        }
        output.write_all(&buffer[..read]).map_err(error)?;
        remaining -= read as u64;
    }
    if input.read(&mut [0]).map_err(error)? != 0 {
        return Err("An archive entry exceeds its declared size".into());
    }
    Ok(())
}
#[derive(Default)]
struct Paths {
    names: HashSet<String>,
    nodes: HashMap<String, bool>,
    size: u64,
    infs: Vec<PathBuf>,
}

impl Paths {
    fn add(
        &mut self,
        root: &Path,
        name: &str,
        directory: bool,
        size: u64,
    ) -> Result<PathBuf, String> {
        let relative = checked_relative(name)?;
        let target = root.join(&relative);
        if size > MAX_PACKAGE
            || size > MAX_EXTRACTED - self.size
            || target.as_os_str().encode_wide().count() >= 260
        {
            return Err("Archive entry exceeds the size or path limit".into());
        }
        let key = relative.to_string_lossy().to_uppercase();
        if !self.names.insert(key) {
            return Err("Duplicate archive entry".into());
        }
        for (index, part) in relative
            .ancestors()
            .filter(|part| !part.as_os_str().is_empty())
            .enumerate()
        {
            let key = part.to_string_lossy().to_uppercase();
            let is_directory = directory || index != 0;
            if let Some(previous) = self.nodes.insert(key, is_directory)
                && previous != is_directory
            {
                return Err("Conflicting archive paths".into());
            }
        }
        if self.nodes.len() > MAX_ENTRIES * 2 {
            return Err("Too many archive files and directories".into());
        }
        self.size += size;
        if !directory && extension(&target, "inf") {
            self.infs.push(target.clone());
        }
        Ok(target)
    }
}
