//! Counts a folder's lines by language and by contributor.

use std::collections::HashMap;
use std::error::Error;
use std::fs;
use std::hash::Hash;
use std::path::Path;

use ignore::WalkBuilder;

use crate::git::GitFolder;
use crate::languages::language_for_extension;

/// Lines and files counted for one language or one contributor.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Tally {
    pub lines: usize,
    pub files: usize,
}

/// Everything RustyLines counted in one folder.
#[derive(Debug, Default)]
pub struct Stats {
    pub languages: HashMap<&'static str, Tally>,
    /// Lines by who last changed them, or `None` when the folder is not inside
    /// a git repository.
    pub contributors: Option<HashMap<String, Tally>>,
}

/// Counts every file under `folder` whose language RustyLines knows.
///
/// Inside a git repository, git decides which files count (see
/// [`GitFolder::files`]) and every line is credited to whoever last changed
/// it. Outside one, hidden files and files a `.gitignore` lists are skipped,
/// the way ripgrep skips them. Lines are counted from the bytes on disk, so
/// files that are not UTF-8 are counted too.
pub fn scan(folder: &Path) -> Result<Stats, Box<dyn Error>> {
    if !folder.is_dir() {
        return Err(format!("'{}' is not a folder", folder.display()).into());
    }
    match GitFolder::open(folder)? {
        Some(git) => scan_repository(&git),
        None => scan_folder(folder),
    }
}

fn scan_repository(git: &GitFolder) -> Result<Stats, Box<dyn Error>> {
    let mut languages = HashMap::new();
    let mut contributors = HashMap::new();
    for file in git.files()? {
        let Some(language) = language_of(&file.on_disk) else {
            continue;
        };
        let contents = read(&file.on_disk)?;
        add(&mut languages, language, count_lines(&contents));
        let by_author = git
            .blame(&file, &contents)
            .map_err(|err| format!("{}: {err}", file.on_disk.display()))?;
        for (author, lines) in by_author {
            add(&mut contributors, author, lines);
        }
    }
    Ok(Stats {
        languages,
        contributors: Some(contributors),
    })
}

fn scan_folder(folder: &Path) -> Result<Stats, Box<dyn Error>> {
    let mut languages = HashMap::new();
    for entry in WalkBuilder::new(folder).require_git(false).build() {
        let entry = entry?;
        if !entry.file_type().is_some_and(|kind| kind.is_file()) {
            continue;
        }
        let Some(language) = language_of(entry.path()) else {
            continue;
        };
        add(&mut languages, language, count_lines(&read(entry.path())?));
    }
    Ok(Stats {
        languages,
        contributors: None,
    })
}

fn language_of(path: &Path) -> Option<&'static str> {
    path.extension()
        .and_then(|extension| extension.to_str())
        .and_then(language_for_extension)
}

fn read(path: &Path) -> Result<Vec<u8>, Box<dyn Error>> {
    fs::read(path).map_err(|err| format!("{}: {err}", path.display()).into())
}

/// Adds one file's lines to a language's or a contributor's tally.
fn add<K: Eq + Hash>(tallies: &mut HashMap<K, Tally>, key: K, lines: usize) {
    let tally = tallies.entry(key).or_default();
    tally.lines += lines;
    tally.files += 1;
}

/// Counts lines the way git and `str::lines` do: a last line without a
/// newline still counts, and an empty file has none.
pub fn count_lines(contents: &[u8]) -> usize {
    let newlines = contents.iter().filter(|&&byte| byte == b'\n').count();
    match contents.last() {
        None | Some(b'\n') => newlines,
        Some(_) => newlines + 1,
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::PathBuf;

    use super::{Tally, count_lines, scan};

    /// A fresh, empty folder under the system's temporary folder.
    fn temp_folder(name: &str) -> PathBuf {
        let folder =
            std::env::temp_dir().join(format!("rustylines-test-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&folder);
        fs::create_dir_all(&folder).unwrap();
        folder
    }

    #[test]
    fn counts_lines_like_git() {
        assert_eq!(count_lines(b""), 0);
        assert_eq!(count_lines(b"one"), 1);
        assert_eq!(count_lines(b"one\n"), 1);
        assert_eq!(count_lines(b"one\ntwo"), 2);
        assert_eq!(count_lines(b"one\r\ntwo\r\n"), 2);
        assert_eq!(count_lines(b"\n\n"), 2);
    }

    #[test]
    fn skips_gitignored_and_hidden_files_and_counts_non_utf8() {
        let folder = temp_folder("scan");
        fs::write(folder.join(".gitignore"), "node_modules/\n").unwrap();
        fs::create_dir_all(folder.join("node_modules/react")).unwrap();
        fs::write(folder.join("node_modules/react/index.js"), "a\nb\nc\n").unwrap();
        fs::create_dir_all(folder.join(".cache")).unwrap();
        fs::write(folder.join(".cache/skip.rs"), "fn main() {}\n").unwrap();
        fs::create_dir_all(folder.join("src")).unwrap();
        fs::write(folder.join("src/app.js"), "let a = 1;\nlet b = 2;\n").unwrap();
        // Latin-1 bytes: not valid UTF-8.
        fs::write(folder.join("src/legacy.c"), b"/* caf\xe9 */\nint x;\n").unwrap();

        let stats = scan(&folder).unwrap();

        assert_eq!(
            stats.languages.get("JavaScript"),
            Some(&Tally { lines: 2, files: 1 })
        );
        assert_eq!(
            stats.languages.get("C"),
            Some(&Tally { lines: 2, files: 1 })
        );
        assert_eq!(stats.languages.get("Rust"), None);
        assert_eq!(stats.languages.len(), 2);
        assert!(stats.contributors.is_none(), "not a git repository");

        fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn refuses_a_path_that_is_not_a_folder() {
        let folder = temp_folder("not-a-folder");
        let file = folder.join("file.rs");
        fs::write(&file, "fn main() {}\n").unwrap();

        let err = scan(&file).unwrap_err().to_string();
        assert!(err.contains("is not a folder"), "{err}");

        fs::remove_dir_all(&folder).unwrap();
    }
}
