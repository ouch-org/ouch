//! Utils related to asking [Y/n] questions to the user.
//!
//! Example:
//!   "Do you want to overwrite 'archive.tar.gz'? [Y/n]"

use std::{
    borrow::Cow,
    io::{self, BufRead, stdin},
    path::{Path, PathBuf},
};

use fs_err as fs;

use crate::{
    accessible::is_running_in_accessible_mode,
    error::{Error, FinalError, Result},
    utils::{
        self, colors,
        formatting::PathFmt,
        io::{is_stdin_dev_null, is_stdin_input, lock_and_flush_output_stdio},
    },
};

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
/// Determines if overwrite questions should be skipped or asked to the user
pub enum QuestionPolicy {
    /// Ask the user every time
    Ask,
    /// Set by `--yes`, will say 'Y' to all overwrite questions
    AlwaysYes,
    /// Set by `--no`, will say 'N' to all overwrite questions
    AlwaysNo,
}

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
/// Determines which action is being questioned
pub enum QuestionAction {
    /// question called from a compression function
    Compression,
    /// question called from a decompression function
    Decompression,
    /// question called from a listing function
    Listing,
}

#[derive(Default)]
/// Determines which action to do when there is a file conflict
pub enum FileConflictOperation {
    #[default]
    /// Cancel the operation
    Cancel,
    /// Overwrite the existing file with the new one
    Overwrite,
    /// Rename the file
    /// It'll be put "_1" at the end of the filename or "_2","_3","_4".. if already exists
    Rename,
    /// Merge conflicting folders
    Merge,
}

/// Check if QuestionPolicy flags were set, otherwise, ask user if they want to overwrite.
pub fn user_wants_to_overwrite(
    path: &Path,
    question_policy: QuestionPolicy,
    question_action: QuestionAction,
) -> Result<FileConflictOperation> {
    use FileConflictOperation as Op;

    match question_policy {
        QuestionPolicy::AlwaysYes => match question_action {
            QuestionAction::Decompression => Ok(Op::Merge),
            QuestionAction::Compression => Ok(Op::Overwrite),
            QuestionAction::Listing => unreachable!("Listing cannot create file conflicts"),
        },
        QuestionPolicy::AlwaysNo => Ok(Op::Cancel),
        QuestionPolicy::Ask => prompt_user_for_file_conflict_resolution(path, question_action),
    }
}

/// Ask the user how to resolve a file or folder conflict.
pub fn prompt_user_for_file_conflict_resolution(
    path: &Path,
    question_action: QuestionAction,
) -> Result<FileConflictOperation> {
    use FileConflictOperation as Op;

    match question_action {
        QuestionAction::Compression => ChoicePrompt::new(
            format!("Handle file conflict for {}:", PathFmt(path)),
            [
                ("rename", Op::Rename, *colors::BLUE),
                ("overwrite", Op::Overwrite, *colors::GREEN),
                ("skip", Op::Cancel, *colors::RED),
            ],
        )
        .ask(),
        QuestionAction::Decompression if path.is_dir() => ChoicePrompt::new(
            format!("Handle file conflict for {}:", PathFmt(path)),
            [
                ("rename", Op::Rename, *colors::BLUE),
                ("merge", Op::Merge, *colors::ORANGE),
                ("skip", Op::Cancel, *colors::RED),
            ],
        )
        .ask(),
        QuestionAction::Decompression => ChoicePrompt::new(
            format!("Handle file conflict for {}:", PathFmt(path)),
            [
                ("rename", Op::Rename, *colors::BLUE),
                ("merge", Op::Merge, *colors::ORANGE),
                ("overwrite", Op::Overwrite, *colors::GREEN),
                ("skip", Op::Cancel, *colors::RED),
            ],
        )
        .ask(),
        QuestionAction::Listing => unreachable!("Listing cannot create file conflicts"),
    }
}

/// Create the file if it doesn't exist and if it does then ask to overwrite it.
///
/// If the user doesn't want to overwrite then we return [`Ok(None)`]
///
/// Returns the new file name in case the user asked to rename the file to avoid
/// the conflict.
///
/// An old file is only removed when `check_before_overwrite` succeeds.
pub fn create_file_or_prompt_on_conflict(
    path: &Path,
    question_policy: QuestionPolicy,
    question_action: QuestionAction,
    check_before_overwrite: impl FnOnce() -> Result<()>,
) -> Result<Option<(fs::File, PathBuf)>> {
    let path = path.to_owned();

    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    // Only the owner can open the file until it gets its final mode
    #[cfg(unix)]
    fs_err::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);

    match options.open(&path) {
        Ok(file) => return Ok(Some((file, path))),
        Err(e) if e.kind() != io::ErrorKind::AlreadyExists => return Err(Error::from(e)),

        Err(_file_already_exists) => {
            // Keep going, will prompt user to solve conflicts
        }
    }

    // Question policy override prompting
    let action = match question_policy {
        QuestionPolicy::AlwaysYes => FileConflictOperation::Overwrite,
        QuestionPolicy::AlwaysNo => FileConflictOperation::Cancel,
        QuestionPolicy::Ask => prompt_user_for_file_conflict_resolution(&path, question_action)?,
    };

    let path_to_create_file = match action {
        FileConflictOperation::Cancel => return Ok(None),
        FileConflictOperation::Merge => path,
        FileConflictOperation::Overwrite => {
            // Refuse an existing directory so overwrite never deletes it
            if path.is_dir() {
                return Err(FinalError::with_title(format!("Cannot compress to {}", PathFmt(&path)))
                    .detail("A directory already exists at this path.")
                    .hint("Remove it or choose a different output file name.")
                    .into());
            }
            check_before_overwrite()?;
            utils::remove_file_or_dir(&path)?;
            path
        }
        FileConflictOperation::Rename => utils::find_available_filename_by_renaming(&path)?,
    };

    let file = options
        .create_new(false)
        .create(true)
        .truncate(true)
        .open(&path_to_create_file)?;
    Ok(Some((file, path_to_create_file)))
}

/// Check if QuestionPolicy flags were set, otherwise, ask the user if they want to continue.
pub fn user_wants_to_continue(
    path: &Path,
    question_policy: QuestionPolicy,
    question_action: QuestionAction,
) -> Result<bool> {
    match question_policy {
        QuestionPolicy::AlwaysYes => Ok(true),
        QuestionPolicy::AlwaysNo => Ok(false),
        QuestionPolicy::Ask => {
            let action = match question_action {
                QuestionAction::Compression => "compress",
                QuestionAction::Decompression => "decompress",
                QuestionAction::Listing => "list",
            };
            let path = format!("{}", PathFmt(path));
            let path = Some(&*path);
            let placeholder = Some("FILE");
            Confirmation::new(&format!("Do you want to {action} 'FILE'?"), placeholder).ask(path)
        }
    }
}

/// Choice dialog for end user with [option1/option2/...] question.
/// Each option is a [Choice] entity, holding a value "T" returned when that option is selected
pub struct ChoicePrompt<'a, T: Default> {
    /// The message to be displayed before the options
    /// e.g.: "Do you want to overwrite 'FILE'?"
    pub prompt: String,

    pub choices: Vec<Choice<'a, T>>,
}

/// A single choice showed as a option to user in a [ChoicePrompt]
/// It holds a label and a color to display to user and a real value to be returned
pub struct Choice<'a, T: Default> {
    label: &'a str,
    value: T,
    color: &'a str,
}

impl<'a, T: Default> ChoicePrompt<'a, T> {
    /// Creates a new Confirmation.
    pub fn new(prompt: impl Into<String>, choices: impl IntoIterator<Item = (&'a str, T, &'a str)>) -> Self {
        Self {
            prompt: prompt.into(),
            choices: choices
                .into_iter()
                .map(|(label, value, color)| Choice { label, value, color })
                .collect(),
        }
    }

    /// Creates user message and receives a input to be compared with choices "label"
    /// and returning the real value of the choice selected
    pub fn ask(mut self) -> Result<T> {
        let message = self.prompt;

        if is_stdin_input() {
            let error = FinalError::with_title("Cannot read input to resolve file conflict")
                .detail(format!("Tried to ask \"{message}\""))
                .detail("Stdin carries the archive and cannot answer the prompt.")
                .hint("Use the yes or no option to answer without a prompt.");
            return Err(error.into());
        }

        if is_stdin_dev_null()? {
            // stdin is /dev/null so the conflict prompt cannot be answered; fail instead of silently skipping
            let error = FinalError::with_title("Cannot read input to resolve file conflict")
                .detail(format!("Tried to ask: \"{message}\""))
                .detail("Stdin is connected to /dev/null, so the prompt cannot be answered.")
                .hint("If using Ouch in scripting, consider using `--yes` and `--no`.");
            return Err(error.into());
        }

        let _locks = lock_and_flush_output_stdio()?;
        let mut stdin_lock = stdin().lock();

        // Ask the same question to end while no valid answers are given
        loop {
            let choice_prompt = if is_running_in_accessible_mode() {
                self.choices
                    .iter()
                    .map(|choice| format!("{}{}{}", choice.color, choice.label, *colors::RESET))
                    .collect::<Vec<_>>()
                    .join("/")
            } else {
                let choices = self
                    .choices
                    .iter()
                    .enumerate()
                    .map(|(index, choice)| {
                        let mut chars = choice.label.chars();
                        let first = chars
                            .next()
                            .expect("dev error, should be reported, we checked this won't happen");
                        let first_formatted = if index == 0 {
                            first.to_ascii_uppercase().to_string()
                        } else {
                            first.to_string()
                        };
                        let rest: String = chars.collect();
                        format!("{}({}){}{}", choice.color, first_formatted, rest, *colors::RESET)
                    })
                    .collect::<Vec<_>>()
                    .join("/");

                format!("[{choices}]")
            };

            eprintln!("{message} {choice_prompt}");

            let mut answer = String::new();
            let bytes_read = stdin_lock.read_line(&mut answer)?;

            if bytes_read == 0 {
                let error = FinalError::with_title("Unexpected EOF when asking question.")
                    .detail("When asking the user:")
                    .detail(format!("  \"{message}\""))
                    .detail("Expected one of the options as answer, but found EOF instead.")
                    .hint("If using Ouch in scripting, consider using `--yes` and `--no`.");

                return Err(error.into());
            }

            answer.make_ascii_lowercase();
            let answer = answer.trim();

            if answer.is_empty() && !self.choices.is_empty() {
                return Ok(self.choices.remove(0).value);
            }

            let chosen_index = self.choices.iter().position(|choice| choice.label.starts_with(answer));

            if let Some(i) = chosen_index {
                return Ok(self.choices.remove(i).value);
            }
        }
    }
}

/// Confirmation dialog for end user with [Y/n] question.
///
/// If the placeholder is found in the prompt text, it will be replaced to form the final message.
pub struct Confirmation<'a> {
    /// The message to be displayed with the placeholder text in it.
    /// e.g.: "Do you want to overwrite 'FILE'?"
    pub prompt: &'a str,

    /// The placeholder text that will be replaced in the `ask` function:
    /// e.g.: Some("FILE")
    pub placeholder: Option<&'a str>,
}

impl<'a> Confirmation<'a> {
    /// Creates a new Confirmation.
    pub const fn new(prompt: &'a str, pattern: Option<&'a str>) -> Self {
        Self {
            prompt,
            placeholder: pattern,
        }
    }

    /// Creates user message and receives a boolean input to be used on the program
    pub fn ask(&self, substitute: Option<&'a str>) -> Result<bool> {
        // When stdin carries the archive take the default answer instead of reading one
        if is_stdin_input() {
            return Ok(true);
        }

        let message = match (self.placeholder, substitute) {
            (None, _) => Cow::Borrowed(self.prompt),
            (Some(_), None) => unreachable!("dev error, should be reported, we checked this won't happen"),
            (Some(placeholder), Some(subs)) => Cow::Owned(self.prompt.replace(placeholder, subs)),
        };

        if is_stdin_dev_null()? {
            // stdin is /dev/null so the prompt cannot be answered; fail instead of silently skipping
            let error = FinalError::with_title("Cannot read input to answer a question")
                .detail(format!("Tried to ask: \"{message}\""))
                .detail("Stdin is connected to /dev/null, so the prompt cannot be answered.")
                .hint("If using Ouch in scripting, consider using `--yes` and `--no`.");
            return Err(error.into());
        }

        let _locks = lock_and_flush_output_stdio()?;
        let mut stdin_lock = stdin().lock();

        // Ask the same question to end while no valid answers are given
        loop {
            if is_running_in_accessible_mode() {
                eprintln!(
                    "{} {}yes{}/{}no{}: ",
                    message,
                    *colors::GREEN,
                    *colors::RESET,
                    *colors::RED,
                    *colors::RESET
                );
            } else {
                eprintln!(
                    "{} [{}Y{}/{}n{}] ",
                    message,
                    *colors::GREEN,
                    *colors::RESET,
                    *colors::RED,
                    *colors::RESET
                );
            }

            let mut answer = String::new();
            let bytes_read = stdin_lock.read_line(&mut answer)?;

            if bytes_read == 0 {
                let error = FinalError::with_title("Unexpected EOF when asking question.")
                    .detail("When asking the user:")
                    .detail(format!("  \"{message}\""))
                    .detail("Expected 'y' or 'n' as answer, but found EOF instead.")
                    .hint("If using Ouch in scripting, consider using `--yes` and `--no`.");

                return Err(error.into());
            }

            answer.make_ascii_lowercase();
            match answer.trim() {
                "" | "y" | "yes" => return Ok(true),
                "n" | "no" => return Ok(false),
                _ => continue, // Try again
            }
        }
    }
}
