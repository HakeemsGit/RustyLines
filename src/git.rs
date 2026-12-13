//! Who last changed each line, from git blame.

use std::collections::HashMap;
use std::error::Error;
use std::path::{Component, Path};

use git2::{ErrorCode, Oid, Repository};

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

        // Blame the last commit, then lay the file as it is on disk over it.
        let committed = self.repo.blame_file(path, None)?;
        let blame = committed.blame_buffer(contents)?;
        for hunk in blame.iter() {
            let author = if hunk.final_commit_id().is_zero() {
                NOT_COMMITTED.to_string()
            } else {
                hunk.final_signature().map_or_else(
                    || "Unknown".to_string(),
                    |signature| String::from_utf8_lossy(signature.name_bytes()).into_owned(),
                )
            };
            *by_author.entry(author).or_default() += hunk.lines_in_hunk();
        }
        Ok(by_author)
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
