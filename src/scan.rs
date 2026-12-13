//! Walks a folder and counts its lines by language and by contributor.

use std::collections::HashMap;
use std::error::Error;
use std::fs;
use std::path::Path;

use ignore::WalkBuilder;

use crate::git::Blamer;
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
/// Hidden files and files that a `.gitignore` lists are skipped, the same way
/// ripgrep skips them, even when the folder is not a git repository. Lines are
/// counted from the bytes on disk, so files that are not UTF-8 are counted too.
pub fn scan(folder: &Path) -> Result<Stats, Box<dyn Error>> {
    if !folder.is_dir() {
        return Err(format!("'{}' is not a folder", folder.display()).into());
    }

    let blamer = Blamer::open(folder)?;
    let mut stats = Stats {
        languages: HashMap::new(),
        contributors: blamer.as_ref().map(|_| HashMap::new()),
    };

    for entry in WalkBuilder::new(folder).require_git(false).build() {
        let entry = entry?;
        if !entry.file_type().is_some_and(|kind| kind.is_file()) {
            continue;
        }
        let path = entry.path();
        let Some(language) = path
            .extension()
            .and_then(|extension| extension.to_str())
            .and_then(language_for_extension)
        else {
            continue;
        };

        let contents = fs::read(path).map_err(|err| format!("{}: {err}", path.display()))?;
        let tally = stats.languages.entry(language).or_default();
        tally.lines += count_lines(&contents);
        tally.files += 1;

        if let (Some(blamer), Some(contributors)) = (&blamer, &mut stats.contributors) {
            let relative = path.strip_prefix(folder)?;
            let by_author = blamer
                .blame(relative, &contents)
                .map_err(|err| format!("{}: {err}", path.display()))?;
            for (author, lines) in by_author {
                let tally = contributors.entry(author).or_default();
                tally.lines += lines;
                tally.files += 1;
            }
        }
    }

    Ok(stats)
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
