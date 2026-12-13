//! Who last changed each line, from git blame.

use std::collections::{HashMap, HashSet};
use std::error::Error;
use std::path::{Component, Path};

use git2::{DiffLineType, DiffOptions, ErrorCode, Oid, Repository};

use crate::scan::count_lines;

/// The name RustyLines shows for lines that are not in any commit yet.
pub const NOT_COMMITTED: &str = "Not committed yet";

/// Answers "who last changed these lines" for files in one git repository.
pub struct Blamer {
    repo: Repository,
    /// The scanned folder's place inside the repository, with `/` separators.
    folder_in_repo: String,
    /// The tree of the current commit, or `None` before the first commit.
    head_tree: Option<Oid>,
}

impl Blamer {
    /// Opens the git repository that contains `folder`.
    ///
    /// Returns `Ok(None)` when `folder` is not inside a git repository with a
    /// working folder.
    pub fn open(folder: &Path) -> Result<Option<Self>, Box<dyn Error>> {
        let repo = match Repository::discover(folder) {
            Ok(repo) => repo,
            Err(err) if err.code() == ErrorCode::NotFound => return Ok(None),
            Err(err) => return Err(err.into()),
        };
        let Some(workdir) = repo.workdir() else {
            return Ok(None);
        };
        let folder_in_repo = repo_path(
            folder
                .canonicalize()?
                .strip_prefix(workdir.canonicalize()?)?,
        )?;
        let head_tree = match repo.head() {
            Ok(head) => Some(head.peel_to_tree()?.id()),
            Err(err) if err.code() == ErrorCode::UnbornBranch => None,
            Err(err) => return Err(err.into()),
        };
        Ok(Some(Self {
            repo,
            folder_in_repo,
            head_tree,
        }))
    }

    /// Counts the lines of one file by who last changed them.
    ///
    /// `relative` is the file's path inside the scanned folder and `contents`
    /// its bytes on disk now, so lines changed since the last commit, and
    /// files never committed, count as [`NOT_COMMITTED`].
    pub fn blame(
        &self,
        relative: &Path,
        contents: &[u8],
    ) -> Result<HashMap<String, usize>, Box<dyn Error>> {
        let path = match (self.folder_in_repo.as_str(), repo_path(relative)?) {
            ("", file) => file,
            (folder, file) => format!("{folder}/{file}"),
        };
        let path = Path::new(&path);

        let mut by_author = HashMap::new();
        if !self.is_committed(path)? {
            let lines = count_lines(contents);
            if lines > 0 {
                by_author.insert(NOT_COMMITTED.to_string(), lines);
            }
            return Ok(by_author);
        }

        // Blame the file as committed, then walk the file on disk: a line the
        // diff marks as added is not committed yet, and every other line is
        // the next unchanged committed line, in order. (libgit2's
        // blame_buffer does this itself, but credits some unchanged lines to
        // the working copy.)
        let blame = self.repo.blame_file(path, None)?;
        let changes = self.uncommitted_changes(path)?;
        let committed_lines: usize = blame.iter().map(|hunk| hunk.lines_in_hunk()).sum();
        let mut unchanged = (1..=committed_lines).filter(|line| !changes.deleted.contains(line));
        for line in 1..=count_lines(contents) {
            let author = if changes.added.contains(&line) {
                NOT_COMMITTED.to_string()
            } else {
                let committed_line = unchanged
                    .next()
                    .ok_or("git blame and git diff disagree about this file's lines")?;
                let hunk = blame
                    .get_line(committed_line)
                    .ok_or("git blame has no author for a committed line")?;
                hunk.final_signature().map_or_else(
                    || "Unknown".to_string(),
                    |signature| String::from_utf8_lossy(signature.name_bytes()).into_owned(),
                )
            };
            *by_author.entry(author).or_default() += 1;
        }
        Ok(by_author)
    }

    /// The lines that differ between the last commit and the file on disk.
    /// The file on disk goes through the repository's own filters first (line
    /// endings, for one), as `git diff` does.
    fn uncommitted_changes(&self, path: &Path) -> Result<Changes, Box<dyn Error>> {
        let tree = self
            .head_tree
            .map(|id| self.repo.find_tree(id))
            .transpose()?;
        let mut options = DiffOptions::new();
        options
            .pathspec(path)
            .disable_pathspec_match(true)
            .context_lines(0)
            .force_text(true);
        let diff = self
            .repo
            .diff_tree_to_workdir(tree.as_ref(), Some(&mut options))?;

        let mut added = HashSet::new();
        let mut deleted = HashSet::new();
        diff.foreach(
            &mut |_, _| true,
            None,
            None,
            Some(&mut |_, _, line| {
                match (line.origin_value(), line.new_lineno(), line.old_lineno()) {
                    (DiffLineType::Addition, Some(new), _) => {
                        added.insert(new as usize);
                    }
                    (DiffLineType::Deletion, _, Some(old)) => {
                        deleted.insert(old as usize);
                    }
                    _ => {}
                }
                true
            }),
        )?;
        Ok(Changes { added, deleted })
    }

    /// Whether the file at this repository path is in the current commit.
    fn is_committed(&self, path: &Path) -> Result<bool, git2::Error> {
        let Some(tree) = self.head_tree else {
            return Ok(false);
        };
        match self.repo.find_tree(tree)?.get_path(path) {
            Ok(_) => Ok(true),
            Err(err) if err.code() == ErrorCode::NotFound => Ok(false),
            Err(err) => Err(err),
        }
    }
}

/// How one file on disk differs from its last commit, by line number.
struct Changes {
    /// Lines of the file on disk that are not in the commit.
    added: HashSet<usize>,
    /// Lines of the committed file that are gone from the file on disk.
    deleted: HashSet<usize>,
}

/// Writes a relative path the way git stores it: `/` between parts, on every
/// operating system.
fn repo_path(path: &Path) -> Result<String, Box<dyn Error>> {
    let mut parts = Vec::new();
    for component in path.components() {
        match component {
            Component::Normal(part) => parts.push(
                part.to_str()
                    .ok_or_else(|| format!("'{}' is not valid UTF-8", path.display()))?,
            ),
            Component::CurDir => {}
            _ => {
                return Err(
                    format!("'{}' is not a path inside the repository", path.display()).into(),
                );
            }
        }
    }
    Ok(parts.join("/"))
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::{Path, PathBuf};

    use git2::{Repository, Signature};

    use super::{Blamer, NOT_COMMITTED, repo_path};
    use crate::scan::{Tally, scan};

    fn temp_folder(name: &str) -> PathBuf {
        let folder =
            std::env::temp_dir().join(format!("rustylines-git-test-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&folder);
        fs::create_dir_all(&folder).unwrap();
        folder
    }

    /// Commits every file in the repository's working folder as `author`.
    fn commit_all(repo: &Repository, author: &str, message: &str) {
        let mut index = repo.index().unwrap();
        index
            .add_all(["*"].iter(), git2::IndexAddOption::DEFAULT, None)
            .unwrap();
        index.write().unwrap();
        let tree = repo.find_tree(index.write_tree().unwrap()).unwrap();
        let signature = Signature::now(author, "author@example.com").unwrap();
        let parent = repo.head().ok().map(|head| head.peel_to_commit().unwrap());
        let parents: Vec<_> = parent.iter().collect();
        repo.commit(
            Some("HEAD"),
            &signature,
            &signature,
            message,
            &tree,
            &parents,
        )
        .unwrap();
    }

    #[test]
    fn repo_paths_use_forward_slashes() {
        assert_eq!(
            repo_path(Path::new("src").join("main.rs").as_path()).unwrap(),
            "src/main.rs"
        );
        assert_eq!(
            repo_path(Path::new("./src/main.rs")).unwrap(),
            "src/main.rs"
        );
        assert_eq!(repo_path(Path::new("")).unwrap(), "");
        assert!(repo_path(Path::new("../outside.rs")).is_err());
    }

    #[test]
    fn counts_lines_by_author_including_uncommitted_work() {
        let folder = temp_folder("blame");
        let repo = Repository::init(&folder).unwrap();
        fs::create_dir_all(folder.join("src")).unwrap();
        fs::write(folder.join("src/lib.rs"), "one\ntwo\nthree\n").unwrap();
        commit_all(&repo, "Ada", "first");
        fs::write(folder.join("src/lib.rs"), "one\ntwo\nthree\nfour\nfive\n").unwrap();
        commit_all(&repo, "Grace", "second");

        // Change one committed line, add one, and add a file never committed.
        fs::write(
            folder.join("src/lib.rs"),
            "one\nTWO\nthree\nfour\nfive\nsix\n",
        )
        .unwrap();
        fs::write(folder.join("src/new.rs"), "a\nb\n").unwrap();

        let stats = scan(&folder).unwrap();
        let contributors = stats.contributors.expect("inside a git repository");

        assert_eq!(contributors.get("Ada"), Some(&Tally { lines: 2, files: 1 }));
        assert_eq!(
            contributors.get("Grace"),
            Some(&Tally { lines: 2, files: 1 })
        );
        assert_eq!(
            contributors.get(NOT_COMMITTED),
            Some(&Tally { lines: 4, files: 2 })
        );
        let blamed: usize = contributors.values().map(|tally| tally.lines).sum();
        let counted: usize = stats.languages.values().map(|tally| tally.lines).sum();
        assert_eq!(blamed, counted, "every counted line has an author");

        fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn a_subfolder_of_a_repository_is_blamed_at_its_own_path() {
        let folder = temp_folder("subfolder");
        let repo = Repository::init(&folder).unwrap();
        fs::create_dir_all(folder.join("app/src")).unwrap();
        fs::write(folder.join("app/src/main.rs"), "fn main() {}\n").unwrap();
        commit_all(&repo, "Ada", "first");

        let stats = scan(&folder.join("app")).unwrap();
        let contributors = stats.contributors.expect("inside a git repository");
        assert_eq!(contributors.get("Ada"), Some(&Tally { lines: 1, files: 1 }));
        assert_eq!(contributors.get(NOT_COMMITTED), None);

        fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn deleted_lines_do_not_shift_credit_to_the_wrong_author() {
        let folder = temp_folder("deleted");
        let repo = Repository::init(&folder).unwrap();
        fs::write(folder.join("a.py"), "a1\na2\n").unwrap();
        commit_all(&repo, "Ada", "first");
        fs::write(folder.join("a.py"), "a1\na2\ng1\ng2\ng3\n").unwrap();
        commit_all(&repo, "Grace", "second");

        // Delete Ada's first line and Grace's middle line.
        fs::write(folder.join("a.py"), "a2\ng1\ng3\n").unwrap();

        let stats = scan(&folder).unwrap();
        let contributors = stats.contributors.expect("inside a git repository");
        assert_eq!(contributors.get("Ada"), Some(&Tally { lines: 1, files: 1 }));
        assert_eq!(
            contributors.get("Grace"),
            Some(&Tally { lines: 2, files: 1 })
        );
        assert_eq!(contributors.get(NOT_COMMITTED), None);

        fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn windows_line_endings_on_disk_are_not_changes() {
        let folder = temp_folder("crlf");
        let repo = Repository::init(&folder).unwrap();
        repo.config()
            .unwrap()
            .set_bool("core.autocrlf", true)
            .unwrap();
        fs::write(folder.join("app.js"), "a\nb\nc\n").unwrap();
        commit_all(&repo, "Ada", "first");

        // Checked out with CRLF line endings, and one line changed.
        fs::write(folder.join("app.js"), "a\r\nB\r\nc\r\n").unwrap();

        let stats = scan(&folder).unwrap();
        let contributors = stats.contributors.expect("inside a git repository");
        assert_eq!(contributors.get("Ada"), Some(&Tally { lines: 2, files: 1 }));
        assert_eq!(
            contributors.get(NOT_COMMITTED),
            Some(&Tally { lines: 1, files: 1 })
        );

        fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn a_repository_with_no_commits_is_all_uncommitted() {
        let folder = temp_folder("unborn");
        Repository::init(&folder).unwrap();
        fs::write(folder.join("main.py"), "print(1)\nprint(2)\n").unwrap();

        let blamer = Blamer::open(&folder).unwrap().expect("a git repository");
        let by_author = blamer
            .blame(Path::new("main.py"), b"print(1)\nprint(2)\n")
            .unwrap();
        assert_eq!(by_author.get(NOT_COMMITTED), Some(&2));
        assert_eq!(by_author.len(), 1);

        fs::remove_dir_all(&folder).unwrap();
    }
}
