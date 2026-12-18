//! Contains Tar-specific building and unpacking functions

#[cfg(unix)]
use std::os::unix::fs::MetadataExt;
use std::{
    cmp::Reverse,
    collections::HashMap,
    io::{self, prelude::*},
    ops::Not,
    path::{Path, PathBuf},
};

use fs_err as fs;
use same_file::Handle;

use crate::{
    QuestionPolicy, Result, UMASK,
    error::FinalError,
    info,
    list::{FileInArchive, ListFileType},
    utils::{
        self, BytesFmt, FileType, FileVisibilityPolicy, PathFmt, canonical_dest_inside_root, canonicalize,
        create_symlink, is_same_file_as_output, read_file_type, resolve_extraction_conflict, sanitize_archive_mode,
        set_permission_mode, validate_dest_inside_root, validate_entry_path, validate_symlink_target,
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
    let mut read_only_dirs_and_modes = Vec::new();

    for entry in archive.entries()? {
        let mut entry = entry?;

        // Set when the user renamed a file so the log can show the real path.
        let mut written = None;

        match entry.header().entry_type() {
            tar::EntryType::Symlink => {
                let raw_path = entry.path()?.into_owned();
                let safe_relpath = validate_entry_path(&raw_path)?;
                let full_path = output_folder.join(&safe_relpath);
                let target = entry
                    .link_name()?
                    .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "Missing symlink target"))?;

                validate_symlink_target(&safe_relpath, &target)?;
                validate_dest_inside_root(output_folder, &full_path)?;

                let Some(dest) = resolve_extraction_conflict(&full_path, question_policy)? else {
                    continue;
                };
                let dest = canonical_dest_inside_root(output_folder, &dest)?;
                create_symlink(&target, &dest)?;
                written = Some(dest);
            }
            tar::EntryType::Link => {
                let raw_link = entry.path()?.into_owned();
                let safe_link_path = validate_entry_path(&raw_link)?;
                let raw_target = entry
                    .link_name()?
                    .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "Missing hardlink target"))?
                    .into_owned();
                let safe_target = validate_entry_path(&raw_target)?;

                let full_link_path = output_folder.join(&safe_link_path);
                let full_target_path = output_folder.join(&safe_target);

                validate_dest_inside_root(output_folder, &full_link_path)?;
                validate_dest_inside_root(output_folder, &full_target_path)?;

                let Some(dest) = resolve_extraction_conflict(&full_link_path, question_policy)? else {
                    continue;
                };
                let dest = canonical_dest_inside_root(output_folder, &dest)?;
                fs::hard_link(&full_target_path, &dest)?;
                written = Some(dest);
            }
            tar::EntryType::Regular | tar::EntryType::GNUSparse => {
                let raw_path = entry.path()?.into_owned();
                let safe_relpath = validate_entry_path(&raw_path)?;
                let full_path = output_folder.join(&safe_relpath);

                validate_dest_inside_root(output_folder, &full_path)?;

                let Some(dest) = resolve_extraction_conflict(&full_path, question_policy)? else {
                    continue;
                };

                let dest = if dest == full_path {
                    entry.unpack_in(output_folder)?;
                    dest
                } else {
                    let dest = canonical_dest_inside_root(output_folder, &dest)?;
                    entry.unpack(&dest)?;
                    dest
                };
                written = Some(dest);
            }
            tar::EntryType::Directory => {
                let original_mode = entry.header().mode()?;
                let mode = sanitize_archive_mode(original_mode) & !*UMASK;
                let is_writeable = (mode & 0o300) == 0o300;

                // this is no-op when dir already exists, errs if a file with another type is found there
                entry.unpack_in(output_folder)?;

                if cfg!(unix) && is_writeable.not() {
                    // We unpacked a read-only directory, make it writeable so that we can
                    // create the files inside of it, by the end, restore the original mode
                    let original_path = entry.path()?.to_path_buf();
                    let safe_relpath = validate_entry_path(&original_path)?;
                    let unpacked = output_folder.join(&safe_relpath);
                    set_permission_mode(&unpacked, mode | 0o300)?;

                    // Store the absolute path because the restore loop runs without changing directory.
                    read_only_dirs_and_modes.push((unpacked, mode));
                }
            }
            _ => continue,
        }

        let unpacked_path = match written {
            Some(path) => path,
            None => output_folder.join(entry.path()?),
        };

        if entry.header().entry_type().is_dir() {
            info!("Directory {} created", PathFmt(&unpacked_path));
        } else {
            info!("extracted ({}) {}", BytesFmt(entry.size()), PathFmt(&unpacked_path));
        }
        files_unpacked += 1;
    }

    // Restore original modes deepest first, a parent without search would block its children
    if cfg!(unix) {
        read_only_dirs_and_modes.sort_by_key(|(path, _)| Reverse(path.components().count()));
        for (path, mode) in &read_only_dirs_and_modes {
            set_permission_mode(path, *mode)?;
        }
    }

    Ok(files_unpacked)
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

            // Avoid compressing the output file into itself
            if let Ok(handle) = output_handle.as_ref()
                && is_same_file_as_output(&path, handle)
            {
                warning!("Cannot compress {} into itself, skipping", PathFmt(output_path));
                continue;
            }

            info!("Compressing {}", PathFmt(&path));

            let (metadata, file_type) = {
                if follow_symlinks {
                    (path.metadata()?, read_file_type(canonicalize(&path)?)?)
                } else {
                    (path.symlink_metadata()?, read_file_type(&path)?)
                }
            };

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
                    Some(target_path) => {
                        let mut header = tar::Header::new_gnu();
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
                    builder.append_file(&path, file.file_mut()).map_err(|err| {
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
                    header.set_entry_type(tar::EntryType::Symlink);
                    header.set_size(0);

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

#[cfg(test)]
mod tests {
    use std::{cell::Cell, io::Cursor, rc::Rc};

    use super::*;

    struct CountingReader<R> {
        inner: R,
        bytes_read: Rc<Cell<usize>>,
    }

    impl<R: Read> Read for CountingReader<R> {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            let n = self.inner.read(buf)?;
            self.bytes_read.set(self.bytes_read.get() + n);
            Ok(n)
        }
    }

    fn tar_with_file(builder: &mut tar::Builder<Vec<u8>>, name: &str, len: usize) {
        let mut header = tar::Header::new_gnu();
        header.set_size(len as u64);
        header.set_cksum();
        builder
            .append_data(&mut header, name, vec![0u8; len].as_slice())
            .unwrap();
    }

    #[test]
    fn list_archive_yields_entries_without_reading_the_whole_archive() {
        const BIG_FILE_LEN: usize = 8 * 1024 * 1024;

        let mut builder = tar::Builder::new(Vec::new());
        tar_with_file(&mut builder, "first.txt", 1);
        tar_with_file(&mut builder, "big.bin", BIG_FILE_LEN);
        let data = builder.into_inner().unwrap();
        let total = data.len();

        let bytes_read = Rc::new(Cell::new(0));
        let reader = CountingReader {
            inner: Cursor::new(data),
            bytes_read: Rc::clone(&bytes_read),
        };
        let mut archive = tar::Archive::new(reader);
        let mut files = list_archive(&mut archive).unwrap();

        let first = files.next().unwrap().unwrap();
        assert_eq!(first.path, Path::new("first.txt"));
        let read_so_far = bytes_read.get();
        assert!(read_so_far < total / 2, "read {read_so_far} of {total} bytes");

        let second = files.next().unwrap().unwrap();
        assert_eq!(second.path, Path::new("big.bin"));
        assert_eq!(second.size, Some(BIG_FILE_LEN as u64));
        assert!(files.next().is_none());
    }
}
