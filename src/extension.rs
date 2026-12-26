//! Our representation of all the supported compression formats.

use std::{
    fmt,
    path::{Path, PathBuf},
};

use CompressionFormat::*;
use bstr::ByteSlice;

use crate::{
    error::{Error, FinalError, Result},
    utils::PathFmt,
    warning,
};

pub const SUPPORTED_EXTENSIONS: &[&str] = &[
    "tar",
    "zip",
    "bz",
    "bz2",
    "bz3",
    "gz",
    "lz4",
    "xz",
    "lzma",
    "lz",
    "sz",
    "zst",
    #[cfg(feature = "unrar")]
    "rar",
    "7z",
    "br",
];

pub const SUPPORTED_ALIASES: &[&str] = &[
    "tgz", "tbz", "tlz4", "txz", "tlzma", "tsz", "tzst", "tlz", "cbt", "cbz", "epub", "cb7", "cbr",
];

#[cfg(not(feature = "unrar"))]
pub const PRETTY_SUPPORTED_EXTENSIONS: &str = "tar, zip, bz, bz2, bz3, gz, lz4, xz, lzma, lz, sz, zst, 7z";
#[cfg(feature = "unrar")]
pub const PRETTY_SUPPORTED_EXTENSIONS: &str = "tar, zip, bz, bz2, bz3, gz, lz4, xz, lzma, lz, sz, zst, rar, 7z";

pub const PRETTY_SUPPORTED_ALIASES: &str = "tgz, tbz, tlz4, txz, tlzma, tsz, tzst, tlz, cbt, cbz, epub, cb7, cbr";

/// A wrapper around `CompressionFormat` that allows combinations like `tgz`
#[derive(Debug, Clone)]
// Keep `PartialEq` only for testing because two formats are the same even if
// their `display_text` does not match (beware of aliases)
#[cfg_attr(test, derive(PartialEq))]
// Should only be built with constructors
#[non_exhaustive]
pub struct Extension {
    /// One extension like "tgz" can be made of multiple CompressionFormats ([Tar, Gz])
    pub compression_formats: Vec<CompressionFormat>,
    /// The input text for this extension, like "tgz", "tar" or "xz"
    display_text: String,
}

impl Extension {
    /// # Panics:
    ///   Will panic if `formats` is empty
    pub fn new(formats: impl Into<Vec<CompressionFormat>>, text: impl ToString) -> Self {
        let compression_formats = formats.into();
        assert!(!compression_formats.is_empty());
        Self {
            compression_formats,
            display_text: text.to_string(),
        }
    }

    pub fn from_format(format: CompressionFormat) -> Self {
        Self {
            compression_formats: vec![format],
            display_text: format.as_str().to_owned(),
        }
    }

    /// Checks if the first format in `compression_formats` is an archive
    pub fn is_archive(&self) -> bool {
        // Index Safety: we check that `compression_formats` is not empty in `Self::new`
        self.compression_formats[0].is_archive_format()
    }
}

impl fmt::Display for Extension {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        self.display_text.fmt(f)
    }
}

#[derive(Copy, Clone, PartialEq, Eq, Debug)]
/// Accepted extensions for input and output
pub enum CompressionFormat {
    /// .gz
    Gzip,
    /// .bz .bz2
    Bzip,
    /// .bz3
    Bzip3,
    /// .lz4
    Lz4,
    /// .xz
    Xz,
    /// .lzma
    Lzma,
    /// .lzip
    Lzip,
    /// .sz
    Snappy,
    /// tar, tgz, tbz, tbz2, tbz3, txz, tlz, tlz4, tlzma, tsz, tzst, cbt
    Tar,
    /// .zst
    Zstd,
    /// .zip, .cbz, .epub
    Zip,
    /// .rar, .cbr
    Rar,
    /// .7z, .cb7
    SevenZip,
    /// .br
    Brotli,
}

impl CompressionFormat {
    pub fn is_archive_format(&self) -> bool {
        // Keep this match without a wildcard `_` so we never forget to update it
        match self {
            Tar | Zip | Rar | SevenZip => true,
            Bzip | Bzip3 | Lz4 | Lzma | Xz | Lzip | Snappy | Zstd | Brotli | Gzip => false,
        }
    }

    pub fn as_str(&self) -> &str {
        match self {
            Tar => "tar",
            Zip => "zip",
            Rar => "rar",
            SevenZip => "7z",
            Brotli => "br",
            Gzip => "gz",
            Bzip => "bz",
            Bzip3 => "bz3",
            Lz4 => "lz4",
            Xz => "xz",
            Lzma => "lzma",
            Lzip => "lz",
            Snappy => "sz",
            Zstd => "zst",
        }
    }
}

fn slice_to_extension(ext: &[u8]) -> Option<Extension> {
    let formats: &[CompressionFormat] = match ext.to_ascii_lowercase().as_slice() {
        b"tar" | b"cbt" => [Tar].as_slice(),
        b"tgz" => [Tar, Gzip].as_slice(),
        b"tbz" | b"tbz2" => [Tar, Bzip].as_slice(),
        b"tbz3" => [Tar, Bzip3].as_slice(),
        b"tlz4" => [Tar, Lz4].as_slice(),
        b"txz" => [Tar, Xz].as_slice(),
        b"tlzma" => [Tar, Lzma].as_slice(),
        b"tlz" => [Tar, Lzip].as_slice(),
        b"tsz" => [Tar, Snappy].as_slice(),
        b"tzst" => [Tar, Zstd].as_slice(),
        b"zip" | b"cbz" | b"epub" => [Zip].as_slice(),
        b"bz" | b"bz2" => [Bzip].as_slice(),
        b"bz3" => [Bzip3].as_slice(),
        b"gz" => [Gzip].as_slice(),
        b"lz4" => [Lz4].as_slice(),
        b"xz" => [Xz].as_slice(),
        b"lzma" => [Lzma].as_slice(),
        b"lz" => [Lzip].as_slice(),
        b"sz" => [Snappy].as_slice(),
        b"zst" => [Zstd].as_slice(),
        b"rar" | b"cbr" => [Rar].as_slice(),
        b"7z" | b"cb7" => [SevenZip].as_slice(),
        b"br" => [Brotli].as_slice(),
        _ => return None,
    };
    let extension_text = ext.to_str_lossy();
    Some(Extension::new(formats, extension_text))
}

fn split_extension_at_end(name: &[u8]) -> Option<(&[u8], Extension)> {
    let (new_name, ext) = name.rsplit_once_str(b".")?;
    if matches!(new_name, b"" | b"." | b"..") {
        return None;
    }
    let ext = slice_to_extension(ext)?;
    Some((new_name, ext))
}

pub fn parse_format_flag(text: &str) -> Result<Vec<Extension>> {
    let extensions: Vec<Extension> = text
        .split('.')
        .filter(|extension| !extension.is_empty())
        .map(|extension| {
            slice_to_extension(extension.as_bytes()).ok_or_else(|| Error::InvalidFormatFlag {
                text: text.to_owned(),
                reason: format!("Unsupported extension '{extension}'"),
            })
        })
        .collect::<Result<_>>()?;

    if extensions.is_empty() {
        return Err(Error::InvalidFormatFlag {
            text: text.to_owned(),
            reason: "Parsing got an empty list of extensions.".to_string(),
        });
    }

    Ok(extensions)
}

/// Extracts extensions from a path.
///
/// Returns both the remaining path and the list of extension objects.
pub fn separate_known_extensions_from_name(path: &Path) -> Result<(&Path, Vec<Extension>)> {
    let mut extensions = vec![];

    let Some(mut name) = path.file_name().and_then(<[u8] as ByteSlice>::from_os_str) else {
        return Ok((path, extensions));
    };

    while let Some((new_name, extension)) = split_extension_at_end(name) {
        name = new_name;
        extensions.insert(0, extension);
        if extensions[0].is_archive() {
            if let Some((_, misplaced_extension)) = split_extension_at_end(name) {
                let mut error = FinalError::with_title("File extensions are invalid for operation").detail(format!(
                    "The archive extension '.{}' can only be placed at the start of the extension list",
                    extensions[0].display_text,
                ));

                if misplaced_extension.compression_formats == extensions[0].compression_formats {
                    error = error.detail(format!(
                        "File: {} contains '.{}' and '.{}'",
                        PathFmt(path),
                        misplaced_extension.display_text,
                        extensions[0].display_text,
                    ));
                }

                return Err(error
                    .hint("You can use `--format` to specify what format to use, examples:")
                    .hint("  ouch compress file.zip.zip file --format zip")
                    .hint("  ouch decompress file --format zst")
                    .hint("  ouch list archive --format tar.gz")
                    .into());
            }
            break;
        }
    }

    if let Ok(name) = name.to_str() {
        let file_stem = name.trim_matches('.');
        if SUPPORTED_EXTENSIONS.contains(&file_stem) || SUPPORTED_ALIASES.contains(&file_stem) {
            warning!("Received a file with name '{file_stem}', but {file_stem} was expected as the extension");
        }
    }

    Ok((name.to_path().unwrap(), extensions))
}

/// Extracts extensions from a path, return only the list of extension objects
pub fn extensions_from_path(path: &Path) -> Result<Vec<Extension>> {
    separate_known_extensions_from_name(path).map(|(_, extensions)| extensions)
}

/// Returns `archive.7z` for the first volume `archive.7z.001` of a split 7z archive.
pub fn split_7z_base(path: &Path) -> Option<PathBuf> {
    let name = path.file_name().and_then(<[u8] as ByteSlice>::from_os_str)?;
    let (base, number) = name.rsplit_once_str(b".")?;
    let (_, extension) = split_extension_at_end(base)?;
    (number == b"001" && extension.compression_formats == [SevenZip]).then(|| path.with_extension(""))
}

/// Panics if formats has an empty list of compression formats
pub fn split_first_compression_format(formats: &[Extension]) -> (CompressionFormat, Vec<CompressionFormat>) {
    let mut extensions: Vec<CompressionFormat> = flatten_compression_formats(formats);
    let first_extension = extensions.remove(0);
    (first_extension, extensions)
}

pub fn flatten_compression_formats(extensions: &[Extension]) -> Vec<CompressionFormat> {
    extensions
        .iter()
        .flat_map(|extension| extension.compression_formats.iter())
        .copied()
        .collect()
}

/// Builds a suggested output file in scenarios where the user tried to compress
/// a folder into a non-archive compression format, for error message purposes
///
/// E.g.: `build_suggestion("file.bz.xz", ".tar")` results in `Some("file.tar.bz.xz")`
pub fn build_archive_file_suggestion(path: &Path, suggested_extension: &str) -> Option<String> {
    let path = path.to_string_lossy();
    // Only inspect the file name: a dotted directory name (e.g. `dir.gz.d/out.zst`)
    // must not be mistaken for the output file's compression extension.
    let file_name = Path::new(&*path).file_name()?.to_string_lossy();
    let file_name_start = path.trim_end_matches(['/', '\\']).len() - file_name.len();
    let mut rest = &path[file_name_start..];
    let mut position_to_insert = file_name_start;

    // Walk through the path to find the first supported compression extension
    while let Some(pos) = rest.find('.') {
        // Use just the text located after the dot we found
        rest = &rest[pos + 1..];
        position_to_insert += pos + 1;

        // If the string contains more chained extensions, clip to the immediate one
        let maybe_extension = {
            let idx = rest.find('.').unwrap_or(rest.len());
            &rest[..idx]
        };

        // If the extension we got is a supported extension, generate the suggestion
        // at the position we found. Extension parsing is case-insensitive, so
        // `OUT.GZ` must produce a suggestion just like `out.gz` does.
        let maybe_extension = maybe_extension.to_ascii_lowercase();
        if SUPPORTED_EXTENSIONS.contains(&maybe_extension.as_str())
            || SUPPORTED_ALIASES.contains(&maybe_extension.as_str())
        {
            let mut path = path.to_string();
            path.insert_str(position_to_insert - 1, suggested_extension);

            return Some(path);
        }
    }

    None
}

#[cfg(test)]
mod tests {
    #[test]
    fn test_extensions_are_case_insensitive() {
        let (name, extensions) = separate_known_extensions_from_name(Path::new("Backup.TAR.Gz")).unwrap();

        assert_eq!(name, Path::new("Backup"));
        let formats: Vec<_> = extensions.iter().flat_map(|ext| &ext.compression_formats).collect();
        assert_eq!(formats, [&Tar, &Gzip]);
        // The user's spelling is kept for messages
        assert_eq!(extensions[0].to_string(), "TAR");
    }

    use super::*;

    #[test]
    fn test_extensions_from_path() {
        let path = Path::new("bolovo.tar.gz");

        let extensions = extensions_from_path(path).unwrap();
        let formats = flatten_compression_formats(&extensions);

        assert_eq!(formats, vec![Tar, Gzip]);
    }

    #[test]
    /// Test extension parsing for input/output files
    fn test_separate_known_extensions_from_name() {
        assert_eq!(
            separate_known_extensions_from_name("file".as_ref()).unwrap(),
            ("file".as_ref(), vec![])
        );
        assert_eq!(
            separate_known_extensions_from_name("tar".as_ref()).unwrap(),
            ("tar".as_ref(), vec![])
        );
        assert_eq!(
            separate_known_extensions_from_name(".tar".as_ref()).unwrap(),
            (".tar".as_ref(), vec![])
        );
        assert_eq!(
            separate_known_extensions_from_name("file.tar".as_ref()).unwrap(),
            ("file".as_ref(), vec![Extension::new([Tar], "tar")])
        );
        assert_eq!(
            separate_known_extensions_from_name("file.tar.gz".as_ref()).unwrap(),
            (
                "file".as_ref(),
                vec![Extension::new([Tar], "tar"), Extension::new([Gzip], "gz")]
            )
        );
        assert_eq!(
            separate_known_extensions_from_name(".tar.gz".as_ref()).unwrap(),
            (".tar".as_ref(), vec![Extension::new([Gzip], "gz")])
        );
    }

    #[test]
    /// Test extension parsing of `--format FORMAT`
    fn test_parse_of_format_flag() {
        assert_eq!(parse_format_flag("tar").unwrap(), vec![Extension::new([Tar], "tar")]);
        assert_eq!(parse_format_flag(".tar").unwrap(), vec![Extension::new([Tar], "tar")]);
        assert_eq!(
            parse_format_flag("tar.gz").unwrap(),
            vec![Extension::new([Tar], "tar"), Extension::new([Gzip], "gz")]
        );
        assert_eq!(
            parse_format_flag(".tar.gz").unwrap(),
            vec![Extension::new([Tar], "tar"), Extension::new([Gzip], "gz")]
        );
        assert_eq!(
            parse_format_flag("..tar..gz.....").unwrap(),
            vec![Extension::new([Tar], "tar"), Extension::new([Gzip], "gz")]
        );

        assert!(parse_format_flag("../tar.gz").is_err());
        assert!(parse_format_flag("targz").is_err());
        assert!(parse_format_flag("tar.gz.unknown").is_err());
        assert!(parse_format_flag(".tar.gz.unknown").is_err());
        assert!(parse_format_flag(".tar.!@#.gz").is_err());
    }

    #[test]
    fn builds_suggestion_correctly() {
        assert_eq!(build_archive_file_suggestion(Path::new("linux.png"), ".tar"), None);
        assert_eq!(
            build_archive_file_suggestion(Path::new("linux.xz.gz.zst"), ".tar").unwrap(),
            "linux.tar.xz.gz.zst"
        );
        assert_eq!(
            build_archive_file_suggestion(Path::new("linux.pkg.xz.gz.zst"), ".tar").unwrap(),
            "linux.pkg.tar.xz.gz.zst"
        );
        assert_eq!(
            build_archive_file_suggestion(Path::new("linux.pkg.zst"), ".tar").unwrap(),
            "linux.pkg.tar.zst"
        );
        assert_eq!(
            build_archive_file_suggestion(Path::new("linux.pkg.info.zst"), ".tar").unwrap(),
            "linux.pkg.info.tar.zst"
        );
        // A dotted directory name is not the output file's extension
        assert_eq!(
            build_archive_file_suggestion(Path::new("dir.gz.d/out.zst"), ".tar").unwrap(),
            "dir.gz.d/out.tar.zst"
        );
        assert_eq!(
            build_archive_file_suggestion(Path::new("dir.gz.d/out.png"), ".tar"),
            None
        );
        // Extension matching is case-insensitive, keeping the user's spelling
        assert_eq!(
            build_archive_file_suggestion(Path::new("OUT.GZ"), ".tar").unwrap(),
            "OUT.tar.GZ"
        );
        assert_eq!(
            build_archive_file_suggestion(Path::new("dir.gz.d/OUT.ZST"), ".tar").unwrap(),
            "dir.gz.d/OUT.tar.ZST"
        );
    }

    #[test]
    fn test_extension_parsing_with_multiple_archive_formats() {
        assert!(separate_known_extensions_from_name("file.tar.zip".as_ref()).is_err());
        assert!(separate_known_extensions_from_name("file.7z.zst.zip.lz4".as_ref()).is_err());
    }
}
