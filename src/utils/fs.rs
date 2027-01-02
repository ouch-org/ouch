//! Filesystem utility functions.

use std::{
    borrow::Cow,
    cmp::Reverse,
    collections::HashMap,
    env,
    ffi::OsString,
    io::{self, BufWriter, Read, Write},
    path::{Path, PathBuf},
    sync::{
        OnceLock,
        atomic::{AtomicBool, Ordering},
    },
    time::SystemTime,
};

use fs_err::{self as fs, PathExt};
use same_file::Handle;

use super::{question::FileConflictOperation, user_wants_to_overwrite};
use crate::{
    FinalError, QuestionPolicy, Result,
    error::Error,
    extension::CompressionFormat,
    info_accessible,
    utils::{PathFmt, QuestionAction, strip_path_ascii_prefix},
    warning,
};

pub fn is_path_stdin(path: &Path) -> bool {
    path.as_os_str() == "-"
}

/// Check if &Path exists, if it does then ask the user if they want to overwrite or rename it.
/// If the user want to overwrite then the file or directory will be removed and returned the same input path
/// If the user want to rename then nothing will be removed and a new path will be returned with a new name
///
/// * `Ok(None)` means the user wants to cancel the operation
/// * `Ok(Some(path))` returns a valid PathBuf without any another file or directory with the same name
/// * `Err(_)` is an error
pub fn resolve_path_conflict(
    path: &Path,
    question_policy: QuestionPolicy,
    question_action: QuestionAction,
) -> Result<Option<PathBuf>> {
    // an input is never replaced or used as the output folder
    if is_input_file(path) {
        warning!("Skipped {} because it is an input file", PathFmt(path));
        mark_entry_failed();
        return Ok(None);
    }

    // a symlink here would send every write behind it out of the output directory
    if fs::symlink_metadata(path).is_ok_and(|md| md.file_type().is_symlink()) {
        // a link cannot be merged into, so only offer rename, overwrite or skip
        return match user_wants_to_overwrite(path, question_policy, QuestionAction::Compression)? {
            FileConflictOperation::Cancel => Ok(None),
            FileConflictOperation::Rename => Ok(Some(find_available_filename_by_renaming(path)?)),
            FileConflictOperation::Overwrite | FileConflictOperation::Merge => {
                fs::remove_file(path)?;
                Ok(Some(path.to_path_buf()))
            }
        };
    }

    if path.fs_err_try_exists()? {
        match user_wants_to_overwrite(path, question_policy, question_action)? {
            FileConflictOperation::Cancel => Ok(None),
            FileConflictOperation::Overwrite => {
                remove_file_or_dir(path)?;
                Ok(Some(path.to_path_buf()))
            }
            FileConflictOperation::Rename => Ok(Some(find_available_filename_by_renaming(path)?)),
            FileConflictOperation::Merge => Ok(Some(path.to_path_buf())),
        }
    } else {
        Ok(Some(path.to_path_buf()))
    }
}

thread_local! {
    // entries not extracted during unpacking on this thread
    static UNEXTRACTED_ENTRIES: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// clear the not-extracted counter before unpacking an input
pub fn reset_unextracted_entries() {
    UNEXTRACTED_ENTRIES.with(|count| count.set(0));
}

/// record that one entry was not extracted whether skipped or refused as unsafe
pub fn mark_entry_unextracted() {
    UNEXTRACTED_ENTRIES.with(|count| count.set(count.get() + 1));
}

/// entries not extracted since the last reset
pub fn unextracted_entries() -> u64 {
    UNEXTRACTED_ENTRIES.with(std::cell::Cell::get)
}

static ENTRY_FAILED: AtomicBool = AtomicBool::new(false);

/// Count an entry ouch could not extract and make the run exit with an error
pub fn mark_entry_failed() {
    mark_entry_unextracted();
    ENTRY_FAILED.store(true, Ordering::Relaxed);
}

/// Whether an entry could not be extracted during this run
pub fn entry_failed() -> bool {
    ENTRY_FAILED.load(Ordering::Relaxed)
}

static INPUT_FILES: OnceLock<Vec<PathBuf>> = OnceLock::new();

/// Remember the input files to keep any output from replacing one of them.
pub fn set_input_files(paths: &[PathBuf]) {
    let inputs = paths.iter().filter_map(|path| fs::canonicalize(path).ok()).collect();
    let _ = INPUT_FILES.set(inputs);
}

fn is_input_file(path: &Path) -> bool {
    INPUT_FILES
        .get()
        .is_some_and(|inputs| fs::canonicalize(path).is_ok_and(|path| inputs.contains(&path)))
}

/// Decide where to extract a file when the path is taken. None means skip it.
pub fn resolve_extraction_conflict(path: &Path, question_policy: QuestionPolicy) -> Result<Option<PathBuf>> {
    let Some((path, replace)) = ask_extraction_conflict(path, question_policy)? else {
        return Ok(None);
    };
    if replace {
        // unlink instead of writing through it, the old entry may be a link or a pipe
        fs::remove_file(&path)?;
    }
    Ok(Some(path))
}

/// Like resolve_extraction_conflict but returns whether the old entry must be removed instead of removing it
pub fn ask_extraction_conflict(path: &Path, question_policy: QuestionPolicy) -> Result<Option<(PathBuf, bool)>> {
    // a directory is merged into, anything else in the way is a conflict
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_dir() => return Ok(Some((path.to_path_buf(), false))),
        Err(_) => return Ok(Some((path.to_path_buf(), false))),
        Ok(metadata) if metadata.is_file() && is_input_file(path) => {
            warning!("Skipped {} because it is an input file", PathFmt(path));
            mark_entry_failed();
            return Ok(None);
        }
        Ok(_) => {}
    }

    // a single file offers rename, overwrite or skip
    match user_wants_to_overwrite(path, question_policy, QuestionAction::Compression)? {
        FileConflictOperation::Cancel => {
            mark_entry_unextracted();
            Ok(None)
        }
        FileConflictOperation::Rename => Ok(Some((find_available_filename_by_renaming(path)?, false))),
        FileConflictOperation::Overwrite | FileConflictOperation::Merge => Ok(Some((path.to_path_buf(), true))),
    }
}

pub fn remove_file_or_dir(path: &Path) -> Result<()> {
    if path.is_dir() {
        if let Ok(cwd) = env::current_dir()
            && matches!(
                (Handle::from_path(path), Handle::from_path(&cwd)),
                (Ok(a), Ok(b)) if a == b
            )
        {
            return Err(
                FinalError::with_title("Refusing to delete the current working directory")
                    .detail(format!("Path {} is the current directory", PathFmt(path)))
                    .hint("Use a different output directory with `--dir` / `-d`")
                    .into(),
            );
        }
        fs::remove_dir_all(path)?;
    } else if path.is_file() || (path.is_symlink() && !path.exists()) {
        // a dangling symlink is removed, a link to a device or pipe like /dev/stdout is written through
        fs::remove_file(path)?;
    }
    Ok(())
}

pub fn file_size(path: &Path) -> Result<u64> {
    Ok(fs::metadata(path)?.len())
}

/// Say you want to write to `archive.tar.gz` but that already exists.
///
/// So the user chooses to `rename` to avoid the conflict (keep both files).
///
/// In this scenario, this function will return `archive_1.tar.gz`, subsequent
/// calls will keep incrementing the number:
///
/// - archive_1.tar.gz
/// - archive_2.tar.gz
/// - archive_3.tar.gz
pub fn find_available_filename_by_renaming(path: &Path) -> Result<PathBuf> {
    fn create_path_with_given_index(path: &Path, i: usize) -> PathBuf {
        let parent = path.parent().unwrap_or_else(|| Path::new(""));
        let file_name = path.file_name().and_then(|s| s.to_str()).unwrap_or("");

        let new_filename = match file_name.split_once('.') {
            Some((stem, extension)) if !stem.is_empty() => format!("{stem}_{i}.{extension}"),
            _ => format!("{file_name}_{i}"),
        };

        parent.join(new_filename)
    }

    for i in 1.. {
        let renamed_path = create_path_with_given_index(path, i);
        // a dangling symlink also takes the name
        if !renamed_path.is_symlink() && !renamed_path.fs_err_try_exists()? {
            return Ok(renamed_path);
        }
    }
    unreachable!()
}

/// Creates a directory at the path, if there is nothing there.
pub fn create_dir_if_non_existent(path: &Path) -> Result<()> {
    if !path.fs_err_try_exists()? {
        fs::create_dir_all(path)?;
        info_accessible!("Directory {} created", PathFmt(path));
    }
    Ok(())
}

/// Ensures the parent directory of a file path exists, creating it if necessary.
/// Lexically normalize a relative path; returns None on absolute or escape via `..`.
pub fn normalize_safe_path(path: &Path) -> Option<PathBuf> {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            std::path::Component::Normal(c) => out.push(c),
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                if !out.pop() {
                    return None;
                }
            }
            std::path::Component::Prefix(_) | std::path::Component::RootDir => return None,
        }
    }
    Some(out)
}

/// Reject ZipSlip-style entry paths; returns the lexically-normalized safe form.
pub fn validate_entry_path(path: &Path) -> Result<PathBuf> {
    normalize_safe_path(path).ok_or_else(|| {
        FinalError::with_title("refusing to extract archive entry with unsafe path")
            .detail(format!("entry: {}", PathFmt(path)))
            .into()
    })
}

/// Reject symlink targets whose relative path would escape the extraction root.
pub fn validate_symlink_target(link_relpath: &Path, target: &Path) -> Result<()> {
    if target.is_absolute() {
        return Ok(());
    }
    let parent = link_relpath.parent().unwrap_or(Path::new(""));
    if normalize_safe_path(&parent.join(target)).is_none() {
        return Err(
            FinalError::with_title("refusing to create symlink escaping extraction root")
                .detail(format!("link: {}  target: {}", PathFmt(link_relpath), PathFmt(target)))
                .into(),
        );
    }
    Ok(())
}

/// Leave out a link that cannot be extracted and go on with the next entry like tar does.
pub fn skip_link(link: &Path, target: &Path, reason: impl std::fmt::Display) {
    warning!("Skipped the link {} to {}: {reason}", PathFmt(link), PathFmt(target));
    mark_entry_failed();
}

/// Refuse to write through an on-disk symlink created by an earlier entry.
/// Walks every existing prefix between root and dest and errors if any component is a symlink.
pub fn validate_dest_inside_root(root: &Path, dest: &Path) -> Result<()> {
    let rel = dest.strip_prefix(root).map_err(|_| {
        FinalError::with_title("refusing to write outside extraction root").detail(format!("dest: {}", PathFmt(dest)))
    })?;
    let parent_count = rel.components().count().saturating_sub(1);
    let mut probe = root.to_path_buf();
    for comp in rel.components().take(parent_count) {
        probe.push(comp);
        match fs::symlink_metadata(&probe) {
            Ok(md) if md.file_type().is_symlink() => {
                return Err(
                    FinalError::with_title("refusing to traverse on-disk symlink during extraction")
                        .detail(format!("path: {}", PathFmt(&probe)))
                        .into(),
                );
            }
            _ => {}
        }
    }
    Ok(())
}

/// Return `dest` under its canonical parent and fail if that parent is outside `root`.
pub fn canonical_dest_inside_root(root: &Path, dest: &Path) -> Result<PathBuf> {
    let file_name = dest.file_name().ok_or_else(|| {
        FinalError::with_title("refusing to extract entry without a final path component")
            .detail(format!("dest: {}", PathFmt(dest)))
    })?;
    let parent = dest.parent().unwrap_or(root);
    let canon_parent = canonicalize(parent)?;
    let canon_root = canonicalize(root)?;
    if !canon_parent.starts_with(&canon_root) {
        return Err(
            FinalError::with_title("refusing to traverse on-disk symlink during extraction")
                .detail(format!("path: {}", PathFmt(&canon_parent)))
                .into(),
        );
    }
    Ok(canon_parent.join(file_name))
}

/// LZMA dictionary memory cap of 256 MiB in KiB as lzma-rust2 expects it
pub const LZMA_MEMLIMIT_KB: u32 = 256 * 1024;

pub fn max_decompressed_bytes() -> u64 {
    env::var("OUCH_MAX_DECOMPRESSED_BYTES")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(u64::MAX)
}

pub struct LimitedReader<R> {
    inner: R,
    remaining: u64,
}

impl<R: Read> LimitedReader<R> {
    pub fn new(inner: R) -> Self {
        Self {
            inner,
            remaining: max_decompressed_bytes(),
        }
    }
}

pub fn copy_limited_decompression<R: Read, W: Write>(reader: R, writer: &mut W) -> io::Result<u64> {
    copy_limited_decompression_shared(reader, writer, &mut max_decompressed_bytes(), None)
}

/// Like `io::copy` but with writes of up to 128 KiB instead of 8 KiB,
/// because `io::copy` reads straight into the buffer of a `BufWriter`
pub fn copy_buffered(reader: &mut impl Read, writer: &mut impl Write, size: Option<u64>) -> io::Result<u64> {
    // Small files do not need a big buffer
    let capacity = size.unwrap_or(u64::MAX).saturating_add(8 * 1024).min(128 * 1024) as usize;
    let mut writer = BufWriter::with_capacity(capacity, writer);
    let copied = io::copy(reader, &mut writer)?;
    writer.flush()?;
    Ok(copied)
}

/// Copies and subtracts the bytes from a limit that all entries of one archive share
pub fn copy_limited_decompression_shared<R: Read, W: Write>(
    reader: R,
    writer: &mut W,
    remaining: &mut u64,
    size: Option<u64>,
) -> io::Result<u64> {
    let mut limited = LimitedReader {
        inner: reader,
        remaining: *remaining,
    };
    let copied = copy_buffered(&mut limited, writer, size);
    *remaining = limited.remaining;
    copied
}

impl<R: Read> Read for LimitedReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }

        if self.remaining == 0 {
            // Probe one byte to tell exactly-at-limit (EOF) from over-limit; discarded on error.
            let mut probe = [0u8; 1];
            return match self.inner.read(&mut probe)? {
                0 => Ok(0),
                _ => Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "decompression output exceeded configured limit (see OUCH_MAX_DECOMPRESSED_BYTES)",
                )),
            };
        }

        let bytes_to_ready = usize::try_from(self.remaining).unwrap_or(usize::MAX).min(buf.len());
        let bytes_read = self.inner.read(&mut buf[..bytes_to_ready])?;

        self.remaining = self.remaining.saturating_sub(bytes_read as u64);
        Ok(bytes_read)
    }
}

/// Reads the umask by setting it to 0 and restoring the old value
#[cfg(unix)]
pub fn read_umask() -> u32 {
    // SAFETY: umask only takes and returns a mode and touches no memory
    let umask = unsafe {
        let umask = libc::umask(0);
        libc::umask(umask);
        umask
    };
    umask as u32
}

/// Windows has no umask
#[cfg(not(unix))]
pub fn read_umask() -> u32 {
    0
}

/// Strip setuid/setgid/sticky bits from an archive-supplied mode.
pub fn sanitize_archive_mode(mode: u32) -> u32 {
    mode & 0o0777
}

/// RAII guard that restores the process CWD on drop.
pub struct CwdGuard(Option<PathBuf>);

impl CwdGuard {
    pub fn new(previous: PathBuf) -> Self {
        Self(Some(previous))
    }
}

impl Drop for CwdGuard {
    fn drop(&mut self) {
        if let Some(p) = self.0.take() {
            let _ = env::set_current_dir(&p);
        }
    }
}

/// Folders made by one extraction, only these get the mode and time stored in the archive
pub struct CreatedDirs {
    root: PathBuf,
    /// Device and inode of each folder with the mode and time it gets at the end
    dirs: HashMap<PathBuf, ((u64, u64), Option<u32>, Option<SystemTime>)>,
    refused: bool,
}

impl CreatedDirs {
    pub fn new(root: &Path) -> Self {
        Self {
            root: root.to_path_buf(),
            dirs: HashMap::new(),
            refused: false,
        }
    }

    /// Remember a refused mode or time for one warning because drives like NTFS and exFAT can refuse all of them
    pub fn note_refused<E>(&mut self, result: std::result::Result<(), E>) {
        self.refused |= result.is_err();
    }

    /// Create missing folders down to `dir` without passing a symlink and keep `mode` and `mtime` if this extraction made `dir`
    pub fn create(&mut self, dir: &Path, mode: Option<u32>, mtime: Option<SystemTime>) -> Result<()> {
        let rel = dir.strip_prefix(&self.root).map_err(|_| {
            FinalError::with_title("refusing to create a directory outside extraction root")
                .detail(format!("dir: {}", PathFmt(dir)))
        })?;
        let mode = mode.map(|mode| sanitize_archive_mode(mode) & !*crate::UMASK);
        // The owner can fill the folder and other users cannot write to it until the end
        let start_mode = mode.map(|mode| (mode | 0o700) & 0o775);
        let mut probe = self.root.clone();
        for comp in rel.components() {
            probe.push(comp);
            match fs::symlink_metadata(&probe) {
                Ok(md) if md.is_dir() => {}
                Ok(md) => {
                    let title = if md.file_type().is_symlink() {
                        "refusing to traverse on-disk symlink during extraction"
                    } else {
                        "refusing to extract into a path that is not a directory"
                    };
                    return Err(FinalError::with_title(title)
                        .detail(format!("path: {}", PathFmt(&probe)))
                        .into());
                }
                Err(_) => {
                    match start_mode.filter(|_| probe == dir) {
                        // The folder of the entry starts with its mode like with bsdtar
                        #[cfg(unix)]
                        Some(start_mode) => {
                            use std::os::unix::fs::DirBuilderExt;
                            std::fs::DirBuilder::new()
                                .mode(start_mode)
                                .create(&probe)
                                .map_err(|err| {
                                    FinalError::with_title(format!("Could not create {}", PathFmt(&probe)))
                                        .detail(err.to_string())
                                })?;
                        }
                        _ => fs::create_dir(&probe)?,
                    }
                    // Windows folders have no mode and are not tracked
                    #[cfg(unix)]
                    {
                        use std::os::unix::fs::MetadataExt;
                        let md = fs::symlink_metadata(&probe)?;
                        self.dirs.insert(probe.clone(), ((md.dev(), md.ino()), None, None));
                    }
                }
            }
        }

        if let Some((id, kept_mode, kept_mtime)) = self.dirs.get_mut(dir) {
            if let Some(mode) = mode {
                // A folder made earlier for other entries gets the start mode now
                self.refused |= set_dir_mode_and_time(dir, *id, start_mode, None).is_err();
                *kept_mode = Some(mode);
            }
            *kept_mtime = mtime.or(*kept_mtime);
        }
        Ok(())
    }

    /// Make a link at `path` and return its place or None when it is skipped
    pub fn place_link(
        &mut self,
        path: &Path,
        target: &Path,
        question_policy: QuestionPolicy,
        make_link: impl Fn(&Path, &Path) -> io::Result<()>,
    ) -> Result<Option<PathBuf>> {
        self.create(path.parent().unwrap_or(path), None, None)?;
        let Some((dest, replace)) = ask_extraction_conflict(path, question_policy)? else {
            return Ok(None);
        };
        let link = canonical_dest_inside_root(&self.root, &dest)?;
        let result = match replace {
            // The old file stays when the link cannot be made and a leftover temporary name is removed on drop
            true => tempfile::Builder::new()
                .prefix(".ouch-tmp-")
                .make_in(link.parent().unwrap_or(&link), |temp| make_link(target, temp))
                .and_then(|temp| fs::rename(temp.path(), &link)),
            false => make_link(target, &link),
        };
        // Windows and drives like exFAT can refuse links
        if let Err(err) = result {
            skip_link(&dest, target, err);
            return Ok(None);
        }
        Ok(Some(dest))
    }

    /// Set the kept modes and times deepest first because a read-only folder would block its subfolders
    pub fn apply(mut self) {
        let mut dirs: Vec<_> = self.dirs.into_iter().collect();
        dirs.sort_by_key(|(path, _)| Reverse(path.components().count()));
        for (path, (id, mode, mtime)) in dirs {
            if mode.is_some() || mtime.is_some() {
                self.refused |= set_dir_mode_and_time(&path, id, mode, mtime).is_err();
            }
        }
        if self.refused {
            warning!("Could not set the mode or time of some files. Drives like NTFS and exFAT can refuse them.");
        }
    }
}

/// Set the mode and time of the folder at `path` if it is still the folder `id`
#[cfg(unix)]
fn set_dir_mode_and_time(path: &Path, id: (u64, u64), mode: Option<u32>, mtime: Option<SystemTime>) -> Result<()> {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};

    use fs_err::os::unix::fs::OpenOptionsExt;

    // Fails on a symlink and skips a folder that was put in place of the created one
    let dir = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
        .open(path)?;
    let md = dir.metadata()?;
    if (md.dev(), md.ino()) == id {
        if let Some(mode) = mode {
            // Keep the setgid bit a new folder inherits from its parent
            dir.set_permissions(std::fs::Permissions::from_mode(mode | (md.mode() & 0o2000)))?;
        }
        if let Some(mtime) = mtime {
            dir.file().set_modified(mtime)?;
        }
    }
    Ok(())
}

#[cfg(not(unix))]
fn set_dir_mode_and_time(_path: &Path, _id: (u64, u64), _mode: Option<u32>, _mtime: Option<SystemTime>) -> Result<()> {
    Ok(())
}

/// Returns current directory, but before change the process' directory to the
/// one that contains the file pointed to by `filename`.
pub fn cd_into_same_dir_as(filename: &Path) -> Result<PathBuf> {
    let previous_location = env::current_dir()?;

    let parent = filename.parent().ok_or(Error::CompressingRootFolder)?;
    env::set_current_dir(parent)?;

    Ok(previous_location)
}

/// Check if a path refers to the same file as the output handle.
pub fn is_same_file_as_output(path: &Path, output_handle: &Handle) -> bool {
    matches!(Handle::from_path(path), Ok(x) if &x == output_handle)
}

/// Check if an IO error is caused by a broken symlink.
///
/// Returns `true` if the error is `NotFound` and the path is a symlink,
/// indicating the symlink target doesn't exist.
pub fn is_broken_symlink_error(error: &io::Error, path: &Path) -> bool {
    error.kind() == io::ErrorKind::NotFound && path.is_symlink()
}

/// Try to detect the file extension by looking for known magic strings
/// Source: <https://en.wikipedia.org/wiki/List_of_file_signatures>
pub fn try_infer_format(path: &Path) -> Option<CompressionFormat> {
    fn is_zip(buf: &[u8]) -> bool {
        buf.len() >= 3
            && buf[..=1] == [0x50, 0x4B]
            && (buf[2..=3] == [0x3, 0x4] || buf[2..=3] == [0x5, 0x6] || buf[2..=3] == [0x7, 0x8])
    }
    fn is_tar(buf: &[u8]) -> bool {
        buf.len() > 261 && buf[257..=261] == [0x75, 0x73, 0x74, 0x61, 0x72]
    }
    fn is_gz(buf: &[u8]) -> bool {
        buf.starts_with(&[0x1F, 0x8B, 0x8])
    }
    fn is_bz2(buf: &[u8]) -> bool {
        buf.starts_with(&[0x42, 0x5A, 0x68])
    }
    fn is_bz3(buf: &[u8]) -> bool {
        buf.starts_with(b"BZ3v1")
    }
    fn is_lzma(buf: &[u8]) -> bool {
        buf.len() >= 14 && buf[0] == 0x5d && (buf[12] == 0x00 || buf[12] == 0xff) && buf[13] == 0x00
    }
    fn is_xz(buf: &[u8]) -> bool {
        buf.starts_with(&[0xFD, 0x37, 0x7A, 0x58, 0x5A, 0x00])
    }
    fn is_lzip(buf: &[u8]) -> bool {
        buf.starts_with(&[0x4C, 0x5A, 0x49, 0x50])
    }
    fn is_lz4(buf: &[u8]) -> bool {
        // ref https://github.com/lz4/lz4/blob/dev/doc/lz4_Frame_format.md
        // Frame magic number 0x184D2204, legacy frame (`lz4 -l`) magic number 0x184C2102
        buf.starts_with(&[0x04, 0x22, 0x4D, 0x18]) || buf.starts_with(&[0x02, 0x21, 0x4C, 0x18])
    }
    fn is_sz(buf: &[u8]) -> bool {
        buf.starts_with(&[0xFF, 0x06, 0x00, 0x00, 0x73, 0x4E, 0x61, 0x50, 0x70, 0x59])
    }
    fn is_zst(buf: &[u8]) -> bool {
        // Zstd frame magic, or a skippable frame magic 0x184D2A50..=0x184D2A5F
        // (RFC 8878 section 3.1.2) such as the one pzstd writes first.
        // Skippable frames may appear anywhere in a stream, including first,
        // and the decoder skips them, so a stream starting with one is
        // usually zstd. Note this is not a guarantee: LZ4 uses the same
        // skippable frames, so an LZ4 stream starting with one is detected
        // as zstd here as well.
        buf.starts_with(&[0x28, 0xB5, 0x2F, 0xFD]) || matches!(buf, [0x50..=0x5F, 0x2A, 0x4D, 0x18, ..])
    }
    fn is_rar(buf: &[u8]) -> bool {
        // ref https://www.rarlab.com/technote.htm#rarsign
        // RAR 5.0 8 bytes length signature: 0x52 0x61 0x72 0x21 0x1A 0x07 0x01 0x00
        // RAR 4.x 7 bytes length signature: 0x52 0x61 0x72 0x21 0x1A 0x07 0x00
        buf.len() >= 7
            && buf.starts_with(&[0x52, 0x61, 0x72, 0x21, 0x1A, 0x07])
            && (buf[6] == 0x00 || (buf.len() >= 8 && buf[6..=7] == [0x01, 0x00]))
    }
    fn is_sevenz(buf: &[u8]) -> bool {
        buf.starts_with(&[0x37, 0x7A, 0xBC, 0xAF, 0x27, 0x1C])
    }

    // Reading a pipe or fifo here would take data the real read needs
    if !path.is_file() {
        return None;
    }

    let buf = {
        let mut buf = [0; 270];

        // Error cause will be ignored, so use std::fs instead of fs_err
        let result = std::fs::File::open(path).map(|mut file| file.read(&mut buf));

        // In case of file open or read failure, could not infer a extension
        if result.is_err() {
            return None;
        }
        buf
    };

    if is_zip(&buf) {
        Some(CompressionFormat::Zip)
    } else if is_tar(&buf) {
        Some(CompressionFormat::Tar)
    } else if is_gz(&buf) {
        Some(CompressionFormat::Gzip)
    } else if is_bz2(&buf) {
        Some(CompressionFormat::Bzip)
    } else if is_bz3(&buf) {
        Some(CompressionFormat::Bzip3)
    } else if is_lzma(&buf) {
        Some(CompressionFormat::Lzma)
    } else if is_xz(&buf) {
        Some(CompressionFormat::Xz)
    } else if is_lzip(&buf) {
        Some(CompressionFormat::Lzip)
    } else if is_lz4(&buf) {
        Some(CompressionFormat::Lz4)
    } else if is_sz(&buf) {
        Some(CompressionFormat::Snappy)
    } else if is_zst(&buf) {
        Some(CompressionFormat::Zstd)
    } else if is_rar(&buf) {
        Some(CompressionFormat::Rar)
    } else if is_sevenz(&buf) {
        Some(CompressionFormat::SevenZip)
    } else {
        None
    }
}

#[inline]
pub fn create_symlink(target: &Path, full_path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    std::os::unix::fs::symlink(target, full_path)?;

    // FIXME: how to detect whether the destination is a folder or a regular file?
    // regular file should use fs::symlink_file
    // folder should use fs::symlink_dir
    #[cfg(windows)]
    std::os::windows::fs::symlink_file(target, full_path)?;

    Ok(())
}

/// Set the mode of an output file and warn when a drive like NTFS or exFAT refuses it
#[cfg(unix)]
pub fn set_mode_or_warn(file: &fs::File, mode: u32) -> io::Result<()> {
    use std::{fs::Permissions, os::unix::fs::PermissionsExt};
    let has_mode = file.metadata()?.permissions().mode() & 0o777 == mode;
    if !has_mode && let Err(err) = file.set_permissions(Permissions::from_mode(mode)) {
        warning!("{err}");
    }
    Ok(())
}

#[cfg(unix)]
#[inline]
pub fn set_permission_mode(path: &Path, mode: u32) -> Result<()> {
    use std::{fs::Permissions, os::unix::fs::PermissionsExt};
    fs::set_permissions(path, Permissions::from_mode(mode))?;
    Ok(())
}

#[cfg(windows)]
#[inline]
pub fn set_permission_mode(_path: &Path, _mode: u32) -> Result<()> {
    Ok(())
}

/// Canonicalize a path.
///
/// On Windows, it strips the `\\?\` extended path prefix that fs::canonicalize
/// adds that would break `strip_prefix` calls involving this path.
pub fn canonicalize(path: impl AsRef<Path>) -> Result<PathBuf> {
    let canonicalized = fs::canonicalize(path.as_ref())?;

    Ok(if cfg!(windows) {
        strip_extended_path_prefix(canonicalized)
    } else {
        canonicalized
    })
}

/// Turns `\\?\C:\dir` into `C:\dir` and `\\?\UNC\server\share` into `\\server\share`.
fn strip_extended_path_prefix(path: PathBuf) -> PathBuf {
    if path.as_os_str().as_encoded_bytes().starts_with(br"\\?\UNC\") {
        let share = strip_path_ascii_prefix(Cow::Owned(path), r"\\?\UNC\").into_owned();
        let mut unc_path = OsString::from(r"\\");
        unc_path.push(share);
        return unc_path.into();
    }
    strip_path_ascii_prefix(Cow::Owned(path), r"\\?\").into_owned()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, strum::EnumIs)]
pub enum FileType {
    Regular,
    Directory,
    Symlink,
}

/// Read the type of the file at `path`, without following symlinks.
///
/// Returns `Ok(None)` for special files (sockets, fifos, block and character devices), which
/// archives cannot store, so callers skip them instead of failing.
pub fn read_file_type(path: impl AsRef<Path>) -> Result<Option<FileType>> {
    use file_type_enum::FileType::*;

    let path = path.as_ref();
    Ok(match file_type_enum::FileType::symlink_read_at(path)? {
        Regular => Some(FileType::Regular),
        Directory => Some(FileType::Directory),
        Symlink => Some(FileType::Symlink),
        _special_file => None,
    })
}

/// Warn that a special file was left out of the archive being built.
pub fn warn_skipping_special_file(path: &Path) {
    crate::warning!(
        "Skipping {}, archives cannot store special files like sockets and fifos",
        PathFmt(path)
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn is_path_stdin_recognizes_dash() {
        assert!(is_path_stdin(Path::new("-")));
    }

    #[test]
    fn is_path_stdin_rejects_normal_paths() {
        assert!(!is_path_stdin(Path::new("file.txt")));
        assert!(!is_path_stdin(Path::new("./-")));
        assert!(!is_path_stdin(Path::new("--")));
        assert!(!is_path_stdin(Path::new("")));
    }

    #[test]
    fn try_infer_format_recognizes_zip_magic() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.zip");
        // Minimal ZIP local file header magic
        std::fs::write(&path, b"PK\x03\x04rest").unwrap();
        assert_eq!(try_infer_format(&path), Some(CompressionFormat::Zip));
    }

    #[test]
    fn try_infer_format_recognizes_gzip_magic() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.gz");
        std::fs::write(&path, b"\x1f\x8b\x08\x00rest").unwrap();
        assert_eq!(try_infer_format(&path), Some(CompressionFormat::Gzip));
    }

    #[test]
    fn try_infer_format_recognizes_zstd_skippable_frame_magic() {
        let dir = tempfile::tempdir().unwrap();
        // Skippable frame magic 0x184D2A50, zero-length payload, then a
        // standard zstd frame magic.
        let path = dir.path().join("a");
        std::fs::write(&path, b"\x50\x2A\x4D\x18\x00\x00\x00\x00\x28\xB5\x2F\xFDrest").unwrap();
        assert_eq!(try_infer_format(&path), Some(CompressionFormat::Zstd));

        // Top of the skippable range (0x184D2A5F) with a payload.
        let path = dir.path().join("b");
        std::fs::write(&path, b"\x5F\x2A\x4D\x18\x04\x00\x00\x00META\x28\xB5\x2F\xFDrest").unwrap();
        assert_eq!(try_infer_format(&path), Some(CompressionFormat::Zstd));

        // Just outside the skippable range is not zstd.
        let path = dir.path().join("c");
        std::fs::write(&path, b"\x60\x2A\x4D\x18\x00\x00\x00\x00\x28\xB5\x2F\xFDrest").unwrap();
        assert_eq!(try_infer_format(&path), None);
    }

    #[test]
    fn try_infer_format_recognizes_lz4_magic() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.lz4");
        std::fs::write(&path, b"\x04\x22\x4d\x18rest").unwrap();
        assert_eq!(try_infer_format(&path), Some(CompressionFormat::Lz4));
    }

    #[test]
    fn try_infer_format_recognizes_lz4_legacy_magic() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.lz4");
        std::fs::write(&path, b"\x02\x21\x4c\x18rest").unwrap();
        assert_eq!(try_infer_format(&path), Some(CompressionFormat::Lz4));
    }

    #[test]
    fn try_infer_format_returns_none_on_unknown() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.bin");
        std::fs::write(&path, b"random bytes here").unwrap();
        assert_eq!(try_infer_format(&path), None);
    }

    #[test]
    fn try_infer_format_returns_none_on_missing_file() {
        assert_eq!(try_infer_format(Path::new("/nonexistent/path/to/nothing")), None);
    }

    #[cfg(unix)]
    #[test]
    fn created_dirs_refuse_symlinked_dir() {
        let root = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink(outside.path(), root.path().join("sub")).unwrap();
        let err = CreatedDirs::new(root.path())
            .create(&root.path().join("sub/inner"), None, None)
            .unwrap_err();
        assert!(err.to_string().contains("symlink"), "{err}");
        assert!(!outside.path().join("inner").exists());
    }

    #[test]
    fn strip_extended_path_prefix_keeps_paths_absolute() {
        for (path, expected) in [
            (r"\\?\C:\dir\file", r"C:\dir\file"),
            (r"\\?\UNC\server\share\file", r"\\server\share\file"),
            (r"\\server\share\file", r"\\server\share\file"),
            (r"C:\UNC\file", r"C:\UNC\file"),
        ] {
            assert_eq!(strip_extended_path_prefix(path.into()).as_os_str(), expected);
        }
    }

    #[cfg(unix)]
    #[test]
    fn canonical_dest_inside_root_refuses_symlinked_parent() {
        let root = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink(outside.path(), root.path().join("sub")).unwrap();
        assert!(canonical_dest_inside_root(root.path(), &root.path().join("sub/file")).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn resolve_extraction_conflict_unlinks_symlink_instead_of_following_it() {
        let root = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let secret = outside.path().join("secret");
        std::fs::write(&secret, "keep").unwrap();
        let link = root.path().join("file");
        std::os::unix::fs::symlink(&secret, &link).unwrap();

        let dest = resolve_extraction_conflict(&link, QuestionPolicy::AlwaysYes).unwrap();
        assert_eq!(dest.as_deref(), Some(link.as_path()));
        assert!(std::fs::symlink_metadata(&link).is_err());
        assert_eq!(std::fs::read_to_string(&secret).unwrap(), "keep");
    }

    #[cfg(unix)]
    #[test]
    fn resolve_path_conflict_unlinks_symlinked_dir_and_keeps_its_target() {
        let root = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        std::fs::write(outside.path().join("old"), "keep").unwrap();
        let link = root.path().join("out");
        std::os::unix::fs::symlink(outside.path(), &link).unwrap();

        let dest = resolve_path_conflict(&link, QuestionPolicy::AlwaysYes, QuestionAction::Decompression).unwrap();
        assert_eq!(dest.as_deref(), Some(link.as_path()));
        assert!(std::fs::symlink_metadata(&link).is_err());
        assert_eq!(std::fs::read_to_string(outside.path().join("old")).unwrap(), "keep");
    }
}
