use std::{ffi::OsString, path::PathBuf};

use clap::{Parser, ValueHint};

// Ouch command line options (docstrings below are part of --help)
#[allow(clippy::doc_markdown)]
/// A command-line utility for easily compressing and decompressing files and directories.
///
/// Supported formats: tar, zip, gz, 7z, xz, lzma, lzip, bz2, bz3, lz4, sz (Snappy), zst, rar and br.
///
/// Repository: https://github.com/ouch-org/ouch
#[derive(Parser, Debug, PartialEq)]
#[command(about, version)]
// Disable rustdoc::bare_urls because rustdoc parses URLs differently than Clap
#[allow(rustdoc::bare_urls)]
pub struct CliArgs {
    /// Skip [Y/n] questions, default to yes
    #[arg(short, long, conflicts_with = "no", global = true)]
    pub yes: bool,

    /// Skip [Y/n] questions, default to no
    #[arg(short, long, global = true)]
    pub no: bool,

    /// Activate accessibility mode, reducing visual noise
    #[arg(short = 'A', long, env = "ACCESSIBLE", global = true)]
    pub accessible: bool,

    /// Silence output
    #[arg(short, long, global = true)]
    pub quiet: bool,

    /// Specify the format of the archive
    #[arg(short, long, global = true)]
    pub format: Option<String>,

    /// Concurrent working threads
    #[arg(short = 'c', long, global = true)]
    pub threads: Option<usize>,

    /// Disable the process sandbox.
    #[arg(long, global = true)]
    pub no_sandbox: bool,

    // Ouch and claps subcommands
    #[command(subcommand)]
    pub cmd: Subcommand,
}

#[derive(Parser, PartialEq, Eq, Debug)]
#[allow(rustdoc::bare_urls, clippy::doc_markdown)]
pub enum Subcommand {
    /// Compress one or more files into one output file
    #[command(visible_alias = "c")]
    Compress {
        /// Files to be compressed
        #[arg(required = true, value_hint = ValueHint::FilePath)]
        files: Vec<PathBuf>,

        /// The resulting file. Its extensions can be used to specify the compression formats
        #[arg(required = true, value_hint = ValueHint::FilePath)]
        output: PathBuf,

        /// Ignore hidden files
        #[arg(short = 'H', long)]
        hidden: bool,

        /// Ignore files matched by git's ignore files
        #[arg(short, long)]
        gitignore: bool,

        /// Compression level, applied to all formats
        #[arg(short, long, group = "compression-level")]
        level: Option<i16>,

        /// Fastest compression level possible,
        /// conflicts with --level and --slow
        #[arg(long, group = "compression-level")]
        fast: bool,

        /// Slowest (and best) compression level possible,
        /// conflicts with --level and --fast
        #[arg(long, group = "compression-level")]
        slow: bool,

        /// Read from target files instead of from symlinks (relevant for `tar`, `zip` and `7z`)
        #[arg(long, short = 'S')]
        follow_symlinks: bool,

        /// Encrypt the archive with this password, only zip and 7z support it
        #[arg(short, long, aliases = ["pass", "pw"], env = "OUCH_COMPRESS_PASSWORD", hide_env_values = true)]
        password: Option<OsString>,
    },
    /// Decompresses one or more files, optionally into another folder
    #[command(visible_alias = "d")]
    Decompress {
        /// Files to be decompressed, or "-" for stdin
        #[arg(required = true, num_args = 1.., value_hint = ValueHint::FilePath)]
        files: Vec<PathBuf>,

        /// Decompress inside OUTPUT_DIR instead of the basename-derived subdirectory
        #[arg(short = 'd', long = "dir", value_hint = ValueHint::FilePath, conflicts_with = "here")]
        output_dir: Option<PathBuf>,

        /// Extract directly into the current directory, like `tar -xf` and `unzip` do
        #[arg(long = "here")]
        here: bool,

        /// Remove the source file after successful decompression
        #[arg(short = 'r', long)]
        remove: bool,

        /// Decompress with password
        #[arg(short, long, aliases = ["pass", "pw"], env = "OUCH_PASSWORD", hide_env_values = true)]
        password: Option<OsString>,
    },
    /// List contents of an archive
    #[command(visible_aliases = ["l", "ls"])]
    List {
        /// Archives whose contents should be listed
        #[arg(required = true, num_args = 1.., value_hint = ValueHint::FilePath)]
        archives: Vec<PathBuf>,

        /// Show archive contents as a tree
        #[arg(short, long)]
        tree: bool,

        /// Show the (uncompressed) size of each file
        #[arg(long)]
        show_size: bool,
        /// Only list entries up to this recursion limit
        #[arg(long)]
        depth: Option<u32>,

        /// List with password
        #[arg(short, long, aliases = ["pass", "pw"], env = "OUCH_PASSWORD", hide_env_values = true)]
        password: Option<OsString>,
    },
}

impl CliArgs {
    /// Parse the command line, normalizing `compress` arguments first.
    ///
    /// Clap cannot handle options placed between the variadic `<FILES>...`
    /// positional and the trailing `<OUTPUT>` positional (clap-rs/clap#5115).
    /// Moving recognized options ahead of the positionals lets all argument
    /// orders parse consistently.
    pub fn parse() -> Self {
        match Self::try_parse_from(std::env::args_os()) {
            Ok(args) => args,
            Err(err) => err.exit(),
        }
    }

    pub fn try_parse_from<I, T>(itr: I) -> Result<Self, clap::Error>
    where
        I: IntoIterator<Item = T>,
        T: Into<OsString> + Clone,
    {
        let args: Vec<OsString> = itr.into_iter().map(Into::into).collect();
        <Self as Parser>::try_parse_from(normalize_compress_args(args))
    }
}

fn normalize_compress_args(args: Vec<OsString>) -> Vec<OsString> {
    let Some(subcommand_index) = find_compress_subcommand(&args) else {
        return args;
    };

    let mut options = Vec::new();
    let mut positionals = Vec::new();
    let mut after_separator = false;
    let mut had_separator = false;
    let mut index = subcommand_index + 1;

    while index < args.len() {
        let arg = args[index].clone();
        if !after_separator && arg == "--" {
            after_separator = true;
            had_separator = true;
            index += 1;
            continue;
        }

        let is_option = !after_separator && arg.to_str().is_some_and(|arg| arg.starts_with('-') && arg != "-");
        if is_option {
            let takes_value = option_takes_separate_value(&arg);
            options.push(arg);
            if takes_value && index + 1 < args.len() {
                index += 1;
                options.push(args[index].clone());
            }
        } else {
            positionals.push(arg);
        }
        index += 1;
    }

    let mut normalized = args[..=subcommand_index].to_vec();
    normalized.extend(options);
    if had_separator {
        normalized.push(OsString::from("--"));
    }
    normalized.extend(positionals);
    normalized
}

fn find_compress_subcommand(args: &[OsString]) -> Option<usize> {
    let mut index = 1;
    while index < args.len() {
        let arg = args[index].to_str()?;
        if arg == "compress" || arg == "c" {
            return Some(index);
        }
        if arg.starts_with('-') && option_takes_separate_value(&args[index]) {
            index += 1;
        }
        index += 1;
    }
    None
}

fn option_takes_separate_value(arg: &OsString) -> bool {
    let Some(arg) = arg.to_str() else {
        return false;
    };
    if matches!(
        arg,
        "--format" | "--threads" | "--level" | "--password" | "--pass" | "--pw"
    ) {
        return true;
    }
    if arg.starts_with("--") {
        return false;
    }
    let Some(shorts) = arg.strip_prefix('-') else {
        return false;
    };
    let mut chars = shorts.chars().peekable();
    while let Some(short) = chars.next() {
        if matches!(short, 'f' | 'c' | 'l' | 'p') {
            return chars.peek().is_none();
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args_splitter(input: &str) -> impl Iterator<Item = &str> {
        input.split_whitespace()
    }

    fn to_paths(iter: impl IntoIterator<Item = &'static str>) -> Vec<PathBuf> {
        iter.into_iter().map(PathBuf::from).collect()
    }

    macro_rules! test {
        ($args:expr, $expected:expr) => {
            let result = match CliArgs::try_parse_from(args_splitter($args)) {
                Ok(result) => result,
                Err(err) => panic!(
                    "CLI result is Err, expected Ok, input: '{}'.\nResult: '{err}'",
                    $args
                ),
            };
            assert_eq!(result, $expected, "CLI result mismatched, input: '{}'.", $args);
        };
    }

    fn mock_cli_args() -> CliArgs {
        CliArgs {
            yes: false,
            no: false,
            accessible: false,
            quiet: false,
            format: None,
            threads: None,
            no_sandbox: false,
            cmd: Subcommand::Decompress {
                // Put a crazy value here so no test can assert it unintentionally
                files: vec!["\x00\x11\x22".into()],
                output_dir: None,
                here: false,
                remove: false,
                password: None,
            },
        }
    }

    #[test]
    fn test_clap_cli_ok() {
        test!(
            "ouch decompress file.tar.gz",
            CliArgs {
                cmd: Subcommand::Decompress {
                    files: to_paths(["file.tar.gz"]),
                    output_dir: None,
                    here: false,
                    remove: false,
                    password: None,
                },
                ..mock_cli_args()
            }
        );
        test!(
            "ouch d file.tar.gz",
            CliArgs {
                cmd: Subcommand::Decompress {
                    files: to_paths(["file.tar.gz"]),
                    output_dir: None,
                    here: false,
                    remove: false,
                    password: None,
                },
                ..mock_cli_args()
            }
        );
        test!(
            "ouch d a b c",
            CliArgs {
                cmd: Subcommand::Decompress {
                    files: to_paths(["a", "b", "c"]),
                    output_dir: None,
                    here: false,
                    remove: false,
                    password: None,
                },
                ..mock_cli_args()
            }
        );

        test!(
            "ouch compress file file.tar.gz",
            CliArgs {
                cmd: Subcommand::Compress {
                    files: to_paths(["file"]),
                    output: PathBuf::from("file.tar.gz"),
                    hidden: false,
                    gitignore: false,
                    level: None,
                    fast: false,
                    slow: false,
                    follow_symlinks: false,
                    password: None,
                },
                ..mock_cli_args()
            }
        );
        test!(
            "ouch compress a b c archive.tar.gz",
            CliArgs {
                cmd: Subcommand::Compress {
                    files: to_paths(["a", "b", "c"]),
                    output: PathBuf::from("archive.tar.gz"),
                    hidden: false,
                    gitignore: false,
                    level: None,
                    fast: false,
                    slow: false,
                    follow_symlinks: false,
                    password: None,
                },
                ..mock_cli_args()
            }
        );
        test!(
            "ouch compress --hidden --gitignore a b c archive.tar.gz",
            CliArgs {
                cmd: Subcommand::Compress {
                    files: to_paths(["a", "b", "c"]),
                    output: PathBuf::from("archive.tar.gz"),
                    hidden: true,
                    gitignore: true,
                    level: None,
                    fast: false,
                    slow: false,
                    follow_symlinks: false,
                    password: None,
                },
                ..mock_cli_args()
            }
        );

        let inputs = [
            "ouch compress a b c output --format tar.gz",
            // https://github.com/clap-rs/clap/issues/5115
            "ouch compress a b c --format tar.gz output",
            "ouch compress a b --format tar.gz c output",
            "ouch compress a --format tar.gz b c output",
            "ouch compress --format tar.gz a b c output",
            "ouch --format tar.gz compress a b c output",
        ];
        for input in inputs {
            test!(
                input,
                CliArgs {
                    cmd: Subcommand::Compress {
                        files: to_paths(["a", "b", "c"]),
                        output: PathBuf::from("output"),
                        hidden: false,
                        gitignore: false,
                        level: None,
                        fast: false,
                        slow: false,
                        follow_symlinks: false,
                        password: None,
                    },
                    format: Some("tar.gz".into()),
                    ..mock_cli_args()
                }
            );
        }

        let inputs = [
            "ouch compress input output --format gz",
            "ouch compress input --format gz output",
            "ouch compress --format gz input output",
            "ouch compress input --format=gz output",
            "ouch compress input -f gz output",
            "ouch compress input -fgz output",
        ];
        for input in inputs {
            test!(
                input,
                CliArgs {
                    cmd: Subcommand::Compress {
                        files: to_paths(["input"]),
                        output: PathBuf::from("output"),
                        hidden: false,
                        gitignore: false,
                        level: None,
                        fast: false,
                        slow: false,
                        follow_symlinks: false,
                        password: None,
                    },
                    format: Some("gz".into()),
                    ..mock_cli_args()
                }
            );
        }

        test!(
            "ouch compress a --hidden -g b --format tar.gz c output",
            CliArgs {
                cmd: Subcommand::Compress {
                    files: to_paths(["a", "b", "c"]),
                    output: PathBuf::from("output"),
                    hidden: true,
                    gitignore: true,
                    level: None,
                    fast: false,
                    slow: false,
                    follow_symlinks: false,
                    password: None,
                },
                format: Some("tar.gz".into()),
                ..mock_cli_args()
            }
        );
    }

    #[test]
    fn test_clap_cli_err() {
        assert!(CliArgs::try_parse_from(args_splitter("ouch c")).is_err());
        assert!(CliArgs::try_parse_from(args_splitter("ouch c input")).is_err());
        assert!(CliArgs::try_parse_from(args_splitter("ouch d")).is_err());
        assert!(CliArgs::try_parse_from(args_splitter("ouch l")).is_err());
        assert!(CliArgs::try_parse_from(args_splitter("ouch decompress --hidden file.tar.gz")).is_err());
        assert!(CliArgs::try_parse_from(args_splitter("ouch list --gitignore file.tar.gz")).is_err());
        assert!(CliArgs::try_parse_from(args_splitter("ouch --hidden compress file file.tar.gz")).is_err());
    }
}
