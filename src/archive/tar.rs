//! Contains Tar-specific building and unpacking functions

#[cfg(unix)]
use std::os::unix::fs::MetadataExt;
use std::{
    collections::{HashMap, HashSet},
    io::{self, prelude::*},
    path::{Path, PathBuf},
    time::{Duration, SystemTime},
};

use fs_err as fs;
use same_file::Handle;

use crate::{
    QuestionPolicy, Result, UMASK,
    error::FinalError,
    info,
    list::{FileInArchive, ListFileType},
    utils::{
        self, BytesFmt, CreatedDirs, FileType, FileVisibilityPolicy, PathFmt, canonical_dest_inside_root, canonicalize,
        create_symlink, is_same_file_as_output, normalize_safe_path, read_file_type, resolve_extraction_conflict,
        skip_link, validate_dest_inside_root, validate_entry_path, validate_symlink_target, warn_skipping_special_file,
    },
    warning,
};

/// Unpacks the archive given by `archive` into the folder given by `into`.
/// Assumes that output_folder is empty
pub fn unpack_archive(reader: impl Read, output_folder: &Path, question_policy: QuestionPolicy) -> Result<u64> {
    let mut archive = tar::Archive::new(reader);
    // Remove the umask bits from every extracted mode
    archive.set_mask(*UMASK);

    let mut files_unpacked = 0;
    let mut dirs = CreatedDirs::new(output_folder);
    // Later hard links need the new path of a file that the user renamed
    let mut renamed = HashMap::new();
    // A later version of a file or link replaces the earlier one without a question like in tar
    let mut own_files = HashSet::new();

    for entry in archive.entries()? {
        let mut entry = entry?;

        // tar skips names with .. skip them here before an old file is replaced
        if entry.path()?.components().any(|c| c == std::path::Component::ParentDir) {
            warning!("Skipped {} because its path contains ..", PathFmt(&entry.path()?));
            crate::utils::mark_entry_unextracted();
            continue;
        }

        // the tar crate would write the sparse map of a PAX sparse file as its content
        let pax_sparse = entry.pax_extensions()?.is_some_and(|mut extensions| {
            extensions.any(|e| e.is_ok_and(|e| e.key_bytes().starts_with(b"GNU.sparse.")))
        });
        if pax_sparse {
            warning!(
                "Skipped {} because PAX sparse files are not supported",
                PathFmt(&entry.path()?)
            );
            crate::utils::mark_entry_failed();
            continue;
        }

        // Set when the user renamed a file so the log can show the real path.
        let mut written = None;

        let safe_relpath = validate_entry_path(&without_root(&entry.path()?))?;
        let full_path = output_folder.join(&safe_relpath);
        let place = renamed.get(&full_path).unwrap_or(&full_path).clone();
        let question_policy = match own_files.contains(&safe_relpath) {
            true => QuestionPolicy::AlwaysYes,
            false => question_policy,
        };

        // Old headers mark a folder with a trailing slash like GNU tar and the tar crate read it
        let is_old_dir = entry.header().as_ustar().is_none() && entry.path_bytes().ends_with(b"/");
        let kind = match entry.header().entry_type() {
            tar::EntryType::Regular if is_old_dir => tar::EntryType::Directory,
            kind => kind,
        };

        match kind {
            tar::EntryType::Symlink => {
                let target = entry
                    .link_name()?
                    .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "Missing symlink target"))?;

                if validate_symlink_target(&safe_relpath, &target).is_err() {
                    skip_link(&full_path, &target, "it leads out of the output folder");
                    continue;
                }
                let Some(link) = dirs.place_link(&place, &target, question_policy, create_symlink)? else {
                    continue;
                };
                written = Some(link);
            }
            tar::EntryType::Link => {
                let raw_target = entry
                    .link_name()?
                    .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "Missing hardlink target"))?;
                let target = normalize_safe_path(&without_root(&raw_target)).map(|path| output_folder.join(path));
                let Some(target) = target.filter(|path| validate_dest_inside_root(output_folder, path).is_ok()) else {
                    let reason = "the target is outside of the output folder or behind a link";
                    skip_link(&full_path, &raw_target, reason);
                    continue;
                };
                let target = renamed.get(&target).unwrap_or(&target);
                let make_link = |target: &Path, link: &Path| std::fs::hard_link(target, link);
                let Some(link) = dirs.place_link(&place, target, question_policy, make_link)? else {
                    continue;
                };
                written = Some(link);
            }
            tar::EntryType::Regular | tar::EntryType::Continuous | tar::EntryType::GNUSparse => {
                validate_dest_inside_root(output_folder, &full_path)?;
                // Parents made here are tracked because a later folder entry may set their mode and time
                dirs.create(full_path.parent().unwrap_or(output_folder), None, None)?;

                let Some(dest) = resolve_extraction_conflict(&place, question_policy)? else {
                    continue;
                };
                let target = canonical_dest_inside_root(output_folder, &dest)?;
                if entry.header().entry_type() == tar::EntryType::GNUSparse {
                    // The tar crate keeps the holes of a sparse file but fails when a drive refuses its mode or time
                    if let Err(err) = entry.unpack(&target) {
                        warning!("{err}");
                        crate::utils::mark_entry_failed();
                    }
                } else {
                    write_file(&mut entry, &target, &mut dirs)?;
                }
                written = Some(dest);
            }
            tar::EntryType::Directory => {
                // A folder replaces an earlier file of the same name like in tar
                if own_files.remove(&safe_relpath) {
                    fs::remove_file(&place)?;
                }
                let header = entry.header();
                let mtime = header.mtime().ok().and_then(unix_time);
                dirs.create(&full_path, Some(header.mode()?), mtime)?;
            }
            tar::EntryType::XGlobalHeader => continue,
            // Devices, fifos and other types are not extracted and exist only in the archive
            _ => {
                warning!(
                    "Skipped {} because fifos, devices and other special entries are not supported",
                    PathFmt(&entry.path()?)
                );
                crate::utils::mark_entry_unextracted();
                continue;
            }
        }

        if written.is_some() {
            own_files.insert(safe_relpath);
        }
        let unpacked_path = written.unwrap_or_else(|| full_path.clone());
        match unpacked_path.file_name() == full_path.file_name() {
            true => renamed.remove(&full_path),
            false => renamed.insert(full_path, unpacked_path.clone()),
        };

        if entry.header().entry_type().is_dir() {
            info!("Directory {} created", PathFmt(&unpacked_path));
        } else {
            info!("extracted ({}) {}", BytesFmt(entry.size()), PathFmt(&unpacked_path));
        }
        files_unpacked += 1;
    }

    dirs.apply();
    Ok(files_unpacked)
}

/// Remove the root and the Windows drive of a name that tar -P stored like GNU tar and bsdtar do
fn without_root(path: &Path) -> PathBuf {
    use std::path::Component::{Prefix, RootDir};
    path.components()
        .filter(|component| !matches!(component, RootDir | Prefix(_)))
        .collect()
}

/// List contents of `archive`, yielding each entry as soon as its header is read
pub fn list_archive<R: Read>(
    archive: &mut tar::Archive<R>,
) -> Result<impl Iterator<Item = Result<FileInArchive>> + '_> {
    let entries = archive.entries()?.map(|file| {
        let file = file?;
        let path = file.path()?.into_owned();
        let size = file.header().size().ok();
        let file_type = get_file_type(file.header(), &file)?;
        Ok(FileInArchive { path, file_type, size })
    });

    Ok(entries)
}

/// Write a file with its final mode from the start like GNU tar and bsdtar
fn write_file(entry: &mut tar::Entry<impl Read>, dest: &Path, dirs: &mut CreatedDirs) -> Result<()> {
    let mtime = entry.header().mtime().ok().and_then(unix_time);
    #[cfg(unix)]
    let mut file = {
        use fs_err::os::unix::fs::OpenOptionsExt;

        use crate::utils::sanitize_archive_mode;

        // An invalid mode field gets the default mode like GNU tar does
        let mode = entry.header().mode().map_or(0o666, sanitize_archive_mode);
        fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(mode)
            .open(dest)?
    };
    #[cfg(not(unix))]
    let mut file = fs::OpenOptions::new().write(true).create_new(true).open(dest)?;
    io::copy(entry, &mut file)?;
    if let Some(mtime) = mtime {
        let times = std::fs::FileTimes::new().set_accessed(mtime).set_modified(mtime);
        dirs.note_refused(file.file().set_times(times));
    }
    Ok(())
}

fn unix_time(secs: u64) -> Option<SystemTime> {
    // Times before 1970 are stored as negative numbers
    let secs = secs as i64;
    let duration = Duration::from_secs(secs.unsigned_abs());
    match secs >= 0 {
        true => SystemTime::UNIX_EPOCH.checked_add(duration),
        false => SystemTime::UNIX_EPOCH.checked_sub(duration),
    }
}

fn get_file_type(header: &tar::Header, file: &tar::Entry<impl Read>) -> Result<ListFileType> {
    Ok(match header.entry_type() {
        tar::EntryType::Directory => ListFileType::Directory,
        tar::EntryType::Symlink => file
            .link_name()?
            .map(|t| ListFileType::Symlink { target: t.into_owned() })
            .unwrap_or(ListFileType::File),
        tar::EntryType::Link => file
            .link_name()?
            .map(|t| ListFileType::Hardlink { target: t.into_owned() })
            .unwrap_or(ListFileType::File),
        _ => ListFileType::File,
    })
}

/// Compresses the archives given by `input_filenames` into the file given previously to `writer`.
pub fn build_archive<W>(
    explicit_paths: &[PathBuf],
    output_path: &Path,
    writer: W,
    file_visibility_policy: FileVisibilityPolicy,
    follow_symlinks: bool,
) -> Result<W>
where
    W: Write,
{
    let mut builder = tar::Builder::new(writer);
    let output_handle = Handle::from_path(output_path);
    let mut seen_inode: HashMap<(u64, u64), PathBuf> = HashMap::new();

    for explicit_path in explicit_paths {
        let previous_location = utils::cd_into_same_dir_as(explicit_path)?;
        let _cwd_guard = utils::CwdGuard::new(previous_location);

        // Unwrap expectation:
        //   paths should be canonicalized by now, and the root directory rejected.
        let filename = explicit_path.file_name().unwrap();

        let iter = file_visibility_policy.workaround_build_walker_or_broken_link_path(explicit_path, filename);

        for entry in iter {
            let path = entry?;

            let (metadata, file_type) = {
                if follow_symlinks {
                    (path.metadata()?, read_file_type(canonicalize(&path)?)?)
                } else {
                    (path.symlink_metadata()?, read_file_type(&path)?)
                }
            };

            // Skip special files before anything opens the path, opening a fifo blocks
            let Some(file_type) = file_type else {
                warn_skipping_special_file(&path);
                continue;
            };

            // Avoid compressing the output file into itself
            if let Ok(handle) = output_handle.as_ref()
                && is_same_file_as_output(&path, handle)
            {
                warning!("Cannot compress {} into itself, skipping", PathFmt(output_path));
                continue;
            }

            info!("Compressing {}", PathFmt(&path));

            // Treat unix hardlinks (ignore directory, since user-created directory hard links are
            // not a thing)
            //
            // TODO: to better support Windows hard links,
            // we should wait for this issue to be resolved:
            // https://github.com/rust-lang/rust/issues/63010
            #[cfg(unix)]
            if metadata.nlink() > 1 && !file_type.is_directory() {
                let inode_identifier = (metadata.dev(), metadata.ino());

                match seen_inode.get(&inode_identifier) {
                    // The file is already stored under this name
                    Some(target_path) if *target_path == path => continue,
                    Some(target_path) => {
                        let mut header = tar::Header::new_gnu();
                        // Some programs apply the mode and time of a hard link to the file
                        header.set_metadata_in_mode(&metadata, tar::HeaderMode::Complete);
                        header.set_entry_type(tar::EntryType::Link);
                        header.set_size(0);

                        builder.append_link(&mut header, &path, target_path).map_err(|err| {
                            FinalError::with_title("Could not create archive")
                                .detail(format!("Error appending hard link {}: {err}", PathFmt(&path)))
                        })?;
                        continue; // skip handling this file
                    }
                    None => {
                        // First time we see this file, let it be processed normally by the
                        // code below, but save it to this hashmap
                        seen_inode.insert(inode_identifier, path.to_path_buf());
                    }
                }
            }

            match file_type {
                FileType::Regular => {
                    let mut file = fs::File::open(&path)?;
                    append_regular_file(&mut builder, &path, file.file_mut()).map_err(|err| {
                        FinalError::with_title("Could not create archive")
                            .detail("Unexpected error while trying to read file")
                            .detail(format!("Error: {err}"))
                    })?;
                }
                FileType::Directory => {
                    builder.append_dir(&path, &path)?;
                }
                FileType::Symlink => {
                    let target_path = path.read_link()?;

                    let mut header = tar::Header::new_gnu();
                    header.set_metadata_in_mode(&metadata, tar::HeaderMode::Complete);

                    builder.append_link(&mut header, &path, &target_path).map_err(|err| {
                        FinalError::with_title("Could not create archive")
                            .detail("Unexpected error while trying to read link")
                            .detail(format!("Error: {err}"))
                    })?;
                }
            }
        }
    }

    Ok(builder.into_inner()?)
}

/// Append a file with exactly the size written in its header.
fn append_regular_file<W: Write>(
    builder: &mut tar::Builder<W>,
    path: &Path,
    file: &mut std::fs::File,
) -> io::Result<()> {
    let metadata = file.metadata()?;
    let size = metadata.len();
    // The tar crate keeps the holes of sparse files
    if has_holes(file, size)? {
        return builder.append_file(path, file);
    }
    let mut header = tar::Header::new_gnu();
    header.set_metadata_in_mode(&metadata, tar::HeaderMode::Complete);
    // A file that shrinks while read gets zero padding and a file that grows is cut as bsdtar does
    let data = file.take(size).chain(io::repeat(0)).take(size);
    builder.append_data(&mut header, path, data)
}

// The tar crate looks for holes only on these systems
#[cfg(any(target_os = "linux", target_os = "android", target_os = "freebsd"))]
fn has_holes(file: &mut std::fs::File, size: u64) -> io::Result<bool> {
    use std::os::fd::AsRawFd;

    // SAFETY: lseek only moves the offset of this open descriptor
    let hole = unsafe { libc::lseek(file.as_raw_fd(), 0, libc::SEEK_HOLE) };
    file.rewind()?;
    Ok(u64::try_from(hole).is_ok_and(|hole| hole < size))
}

#[cfg(not(any(target_os = "linux", target_os = "android", target_os = "freebsd")))]
fn has_holes(_file: &mut std::fs::File, _size: u64) -> io::Result<bool> {
    Ok(false)
}
