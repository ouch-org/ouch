//! Some implementation helpers related to the 'list' command.

use std::{
    fmt,
    io::{BufWriter, Write, stdout},
    path::{Component, Path, PathBuf},
};

use self::tree::Tree;
use crate::{
    Result,
    accessible::is_running_in_accessible_mode,
    utils::{BytesFmt, NoQuotePathFmt, PathFmt},
};

/// Options controlling how archive contents should be listed
#[derive(Debug, Clone, Copy)]
pub struct ListOptions {
    /// Whether to show a tree view
    pub tree: bool,

    /// Whether to suppress extra output like symlink targets (for scripting)
    pub quiet: bool,

    /// Only list entries up to this recursion limit, `None` means no limit
    pub depth: Option<u32>,

    /// Whether to show the (uncompressed) size of each file
    pub show_size: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ListFileType {
    File,
    Directory,
    Symlink { target: PathBuf },
    Hardlink { target: PathBuf },
}

/// Represents a single file in an archive, used in `list::list_files()`
#[derive(Debug, Clone)]
pub struct FileInArchive {
    /// The file path
    pub path: PathBuf,

    /// The type of file
    pub file_type: ListFileType,

    /// The uncompressed size of the entry, when the format reports it
    pub size: Option<u64>,
}

/// Actually print the files
/// Returns an Error, if one of the files can't be read
pub fn list_files(
    archive: &Path,
    files: impl IntoIterator<Item = Result<FileInArchive>>,
    list_options: ListOptions,
) -> Result<()> {
    let mut out = BufWriter::new(stdout().lock());

    if !list_options.quiet {
        let _ = writeln!(out, "Archive: {}", PathFmt(archive));
    }

    if list_options.tree {
        let tree = files.into_iter().collect::<Result<Tree>>()?;
        tree.print(&mut out, list_options.depth, list_options.show_size);
    } else {
        for file in files {
            let FileInArchive { path, file_type, size } = file?;
            if let Some(depth) = list_options.depth
                && depth_of(&path) > depth
            {
                continue;
            }
            print_size_column(&mut out, list_options.show_size, &file_type, size);
            print_entry(&mut out, NoQuotePathFmt(&path), &file_type, list_options.quiet);
        }
    }
    Ok(())
}

fn depth_of(path: &Path) -> u32 {
    path.components()
        .filter(|component| matches!(component, Component::Normal(_)))
        .count() as u32
}

/// Print the leading size column used by `--show-size`.
///
/// Files get their size formatted like the rest of `ouch`'s output, while
/// directories (and entries whose size is unknown) get a blank column of the
/// same width so everything stays aligned.
fn print_size_column(out: &mut impl Write, show_size: bool, file_type: &ListFileType, size: Option<u64>) {
    if !show_size {
        return;
    }

    if let Some(size) = size
        && !matches!(file_type, ListFileType::Directory)
    {
        let _ = write!(out, "{}  ", BytesFmt(size));
    } else {
        // `BytesFmt` renders as 10 columns, keep the padding in sync with it.
        let _ = write!(out, "{:>10}  ", "");
    }
}

/// Print an entry and highlight directories, either by coloring them
/// if that's supported or by adding a trailing /
fn print_entry(out: &mut impl Write, name: impl fmt::Display, file_type: &ListFileType, quiet: bool) {
    use crate::utils::colors::*;

    match file_type {
        ListFileType::File => {
            let _ = writeln!(out, "{name}");
        }
        ListFileType::Symlink { target } | ListFileType::Hardlink { target } => {
            if quiet {
                // In quiet mode, just print the name (like a regular file)
                // This allows scripts to process the list without parsing arrows
                let _ = writeln!(out, "{}{name}{}", *CYAN, *ALL_RESET);
                return;
            }

            let suffix = if matches!(file_type, ListFileType::Hardlink { .. }) {
                " (hardlink)"
            } else {
                ""
            };

            if is_running_in_accessible_mode() {
                let _ = writeln!(out, "{name} -> {}{suffix}", NoQuotePathFmt(target));
            } else {
                let _ = writeln!(
                    out,
                    "{c}{name}{r} {c}-> {c}{target}{suffix}{r}",
                    c = *CYAN,
                    r = *ALL_RESET,
                    target = NoQuotePathFmt(target)
                );
            }
        }
        ListFileType::Directory => {
            let name_str = name.to_string();
            let display_name = name_str.strip_suffix('/').unwrap_or(&name_str);

            let output = if *DISABLE_COLORED_TEXT || is_running_in_accessible_mode() {
                // Don't use colors and print trailing slash to mark directories
                format!("{display_name}/")
            } else {
                // Normal mode: use colors without trailing slash
                format!("{}{}{}{}", *BLUE, *STYLE_BOLD, display_name, *ALL_RESET)
            };

            let _ = writeln!(out, "{output}");
        }
    }
}

/// Since archives store files as a list of entries -> without direct
/// directory structure (the directories are however part of the name),
/// we have to construct the tree structure ourselves to be able to
/// display them as a tree
mod tree {
    use std::{
        ffi::{OsStr, OsString},
        io::Write,
        path,
    };

    use indexmap::IndexMap;

    use super::{FileInArchive, ListFileType};
    use crate::warning;

    /// Directory tree
    #[derive(Debug, Default)]
    pub struct Tree {
        file: Option<FileInArchive>,
        children: IndexMap<OsString, Tree>,
    }

    impl Tree {
        /// Insert a file into the tree
        pub fn insert(&mut self, file: FileInArchive) {
            self.insert_(file.clone(), file.path.iter());
        }
        /// Insert file by traversing the tree recursively
        fn insert_(&mut self, file: FileInArchive, mut path: path::Iter) {
            // Are there more components in the path? -> traverse tree further
            if let Some(part) = path.next() {
                // Either insert into an existing child node or create a new one
                if let Some(t) = self.children.get_mut(part) {
                    t.insert_(file, path)
                } else {
                    let mut child = Self::default();
                    child.insert_(file, path);
                    self.children.insert(part.to_os_string(), child);
                }
            } else {
                // `path` was empty -> we reached our destination and can insert
                // `file`, assuming there is no file already there (which meant
                // there were 2 files with the same name in the same directory
                // which should be impossible in any sane file system)
                match &self.file {
                    None => self.file = Some(file),
                    Some(file) => {
                        warning!(
                            "multiple files with the same name in a single directory ({})",
                            super::NoQuotePathFmt(&file.path),
                        );
                    }
                }
            }
        }

        /// Print the file tree using Unicode line characters
        pub fn print(&self, out: &mut impl Write, max_depth: Option<u32>, show_size: bool) {
            // At depth zero a leading ./ can still be visible. Draw branches only for visible roots.
            let mut roots = self
                .children
                .iter()
                .filter(|(name, _)| max_depth.is_none_or(|max| super::depth_of(name.as_ref()) <= max))
                .peekable();
            while let Some((name, subtree)) = roots.next() {
                subtree.print_(out, name, "", roots.peek().is_none(), 1, max_depth, show_size);
            }
        }
        /// Print the tree by traversing it recursively
        #[allow(clippy::too_many_arguments)]
        fn print_(
            &self,
            out: &mut impl Write,
            name: &OsStr,
            prefix: &str,
            last: bool,
            depth: u32,
            max_depth: Option<u32>,
            show_size: bool,
        ) {
            // If there are no further elements in the parent directory, add
            // "└── " to the prefix, otherwise add "├── "
            let final_part = match last {
                true => draw::FINAL_LAST,
                false => draw::FINAL_BRANCH,
            };

            let file_type = match &self.file {
                Some(FileInArchive { file_type, .. }) => file_type.clone(),
                // If we don't have a file entry but have children, it's an implicit directory
                None => ListFileType::Directory,
            };
            // The size column, if any, comes before the tree branches so entries stay aligned.
            let size = self.file.as_ref().and_then(|file| file.size);
            super::print_size_column(out, show_size, &file_type, size);
            let _ = write!(out, "{prefix}{final_part}");
            super::print_entry(
                out,
                super::NoQuotePathFmt(name.as_ref()),
                &file_type,
                false, // Always show targets in tree view, regardless of --quiet flag
            );

            let depth = depth + super::depth_of(name.as_ref()) - 1;

            // Stop before descending past the requested depth
            if max_depth.is_some_and(|max| depth >= max) {
                return;
            }

            // Construct prefix for children, adding either a line if this isn't
            // the last entry in the parent dir or empty space if it is.
            let mut prefix = prefix.to_owned();
            prefix.push_str(match last {
                true => draw::PREFIX_EMPTY,
                false => draw::PREFIX_LINE,
            });
            // Recursively print all children
            for (i, (name, subtree)) in self.children.iter().enumerate() {
                subtree.print_(
                    out,
                    name,
                    &prefix,
                    i == self.children.len() - 1,
                    depth + 1,
                    max_depth,
                    show_size,
                );
            }
        }
    }

    impl FromIterator<FileInArchive> for Tree {
        fn from_iter<I: IntoIterator<Item = FileInArchive>>(iter: I) -> Self {
            let mut tree = Self::default();
            for file in iter {
                tree.insert(file);
            }
            tree
        }
    }

    /// Constants containing the visual parts of which the displayed tree
    /// is constructed.
    ///
    /// They fall into 2 categories: the `PREFIX_*` parts form the first
    /// `depth - 1` parts while the `FINAL_*` parts form the last part,
    /// right before the entry itself
    ///
    /// `PREFIX_EMPTY`: the corresponding dir is the last entry in its parent dir
    /// `PREFIX_LINE`: there are other entries after the corresponding dir
    /// `FINAL_LAST`: this entry is the last entry in its parent dir
    /// `FINAL_BRANCH`: there are other entries after this entry
    mod draw {
        /// the corresponding dir is the last entry in its parent dir
        pub const PREFIX_EMPTY: &str = "   ";
        /// there are other entries after the corresponding dir
        pub const PREFIX_LINE: &str = "│  ";
        /// this entry is the last entry in its parent dir
        pub const FINAL_LAST: &str = "└── ";
        /// there are other entries after this entry
        pub const FINAL_BRANCH: &str = "├── ";
    }
}
