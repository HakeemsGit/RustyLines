//! Which files belong to a git repository, and who last changed each line.

use std::collections::{HashMap, HashSet};
use std::error::Error;
use std::ffi::OsString;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use git2::{DiffLineType, DiffOptions, ErrorCode, FileMode, Oid, Repository, StatusOptions};

use crate::scan::count_lines;

/// The name RustyLines shows for lines that are not in any commit yet.
pub const NOT_COMMITTED: &str = "Not committed yet";

/// A folder inside a git repository's working folder.
pub struct GitFolder {
    repo: Repository,
    /// The repository's working folder.
    workdir: PathBuf,
    /// The scanned folder's place inside the repository, with `/` separators;
    /// empty at the top of the repository.
    folder_in_repo: PathBuf,
    /// The tree of the current commit, or `None` before the first commit.
    head_tree: Option<Oid>,
}

/// One file of the repository.
pub struct GitFile {
    /// The path git knows the file by, with `/` separators.
    pub in_repo: PathBuf,
    /// Where the file is on disk.
    pub on_disk: PathBuf,
}

impl GitFolder {
    /// Opens the git repository whose working folder contains `folder`.
    ///
    /// Returns `Ok(None)` when `folder` is not inside a repository's working
    /// folder: no repository at all, a bare one, or one whose working folder
    /// is somewhere else (a separate git directory, or a symlink that leads
    /// out of the repository).
    pub fn open(folder: &Path) -> Result<Option<Self>, Box<dyn Error>> {
        let repo = match Repository::discover(folder) {
            Ok(repo) => repo,
            Err(err) if err.code() == ErrorCode::NotFound => return Ok(None),
            Err(err) => return Err(err.into()),
        };
        let Some(workdir) = repo.workdir().map(Path::to_path_buf) else {
            return Ok(None);
        };
        let folder = folder.canonicalize()?;
        let Ok(inside) = folder.strip_prefix(workdir.canonicalize()?) else {
            return Ok(None);
        };
        let folder_in_repo = git_path(inside);
        let head_tree = match repo.head() {
            Ok(head) => Some(head.peel_to_tree()?.id()),
            Err(err) if err.code() == ErrorCode::UnbornBranch => None,
            Err(err) => return Err(err.into()),
        };
        Ok(Some(Self {
            repo,
            workdir,
            folder_in_repo,
            head_tree,
        }))
    }

    /// The files under the folder that belong to the repository, as git
    /// counts them: every tracked file, even one a `.gitignore` matches, and
    /// every new file git does not ignore. Submodules are other repositories
    /// and are left out, and so are symlinks and tracked files that have been
    /// deleted from the working folder.
    pub fn files(&self) -> Result<Vec<GitFile>, Box<dyn Error>> {
        let mut options = StatusOptions::new();
        options
            .include_unmodified(true)
            .include_untracked(true)
            .recurse_untracked_dirs(true)
            .include_ignored(false)
            .exclude_submodules(true);
        if !self.folder_in_repo.as_os_str().is_empty() {
            options
                .pathspec(self.folder_in_repo.as_path())
                .disable_pathspec_match(true);
        }

        let mut files = Vec::new();
        for entry in self.repo.statuses(Some(&mut options))?.iter() {
            let in_repo = path_from_git(entry.path_bytes())?;
            let on_disk = self.workdir.join(&in_repo);
            match fs::symlink_metadata(&on_disk) {
                Ok(metadata) if metadata.is_file() => files.push(GitFile { in_repo, on_disk }),
                // A symlink, or a nested repository, which git lists as one
                // untracked folder.
                Ok(_) => {}
                // Tracked, but deleted from the working folder (or a folder
                // on the way to it has been replaced by a file).
                Err(err)
                    if matches!(err.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => {}
                Err(err) => return Err(format!("{}: {err}", on_disk.display()).into()),
            }
        }
        Ok(files)
    }

    /// Counts the lines of one file by who last changed them.
    ///
    /// `contents` is the file's bytes on disk now, so lines changed since the
    /// last commit, and files never committed, count as [`NOT_COMMITTED`].
    pub fn blame(
        &self,
        file: &GitFile,
        contents: &[u8],
    ) -> Result<HashMap<String, usize>, Box<dyn Error>> {
        let path = file.in_repo.as_path();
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

    /// Whether the current commit has a regular file at this path. A file
    /// that has replaced a committed folder, symlink or submodule is new.
    fn is_committed(&self, path: &Path) -> Result<bool, git2::Error> {
        let Some(tree) = self.head_tree else {
            return Ok(false);
        };
        match self.repo.find_tree(tree)?.get_path(path) {
            Ok(entry) => Ok([FileMode::Blob, FileMode::BlobExecutable]
                .map(i32::from)
                .contains(&entry.filemode())),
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

/// Writes a relative path the way git does: `/` between parts, on every
/// operating system.
fn git_path(relative: &Path) -> PathBuf {
    let mut joined = OsString::new();
    for part in relative.components() {
        if !joined.is_empty() {
            joined.push("/");
        }
        joined.push(part.as_os_str());
    }
    PathBuf::from(joined)
}

/// A path as git stores it, which is bytes, as a path on this system.
#[cfg(unix)]
fn path_from_git(bytes: &[u8]) -> Result<PathBuf, Box<dyn Error>> {
    use std::os::unix::ffi::OsStrExt;
    Ok(PathBuf::from(std::ffi::OsStr::from_bytes(bytes)))
}

/// A path as git stores it, which is bytes, as a path on this system. Git for
/// Windows stores paths as UTF-8.
#[cfg(not(unix))]
fn path_from_git(bytes: &[u8]) -> Result<PathBuf, Box<dyn Error>> {
    match std::str::from_utf8(bytes) {
        Ok(path) => Ok(PathBuf::from(path)),
        Err(_) => Err(format!(
            "git lists '{}', which is not a UTF-8 path",
            String::from_utf8_lossy(bytes)
        )
        .into()),
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::{Path, PathBuf};

    use git2::{Repository, RepositoryInitOptions, Signature};

    use super::{NOT_COMMITTED, git_path};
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
        commit_index(repo, author, message);
    }

    /// Commits the index as it stands as `author`.
    fn commit_index(repo: &Repository, author: &str, message: &str) {
        let mut index = repo.index().unwrap();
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

    fn total_lines(tallies: impl IntoIterator<Item = Tally>) -> usize {
        tallies.into_iter().map(|tally| tally.lines).sum()
    }

    #[test]
    fn git_paths_use_forward_slashes() {
        assert_eq!(
            git_path(&Path::new("src").join("main.rs")),
            PathBuf::from("src/main.rs")
        );
        assert_eq!(git_path(Path::new("")), PathBuf::new());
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
        assert_eq!(
            total_lines(contributors.into_values()),
            total_lines(stats.languages.into_values()),
            "every counted line has an author"
        );

        fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn a_subfolder_counts_only_its_own_files_at_their_own_paths() {
        let folder = temp_folder("subfolder");
        let repo = Repository::init(&folder).unwrap();
        fs::create_dir_all(folder.join("app/src")).unwrap();
        fs::write(folder.join("app/src/main.rs"), "fn main() {}\n").unwrap();
        fs::create_dir_all(folder.join("tools")).unwrap();
        fs::write(folder.join("tools/build.rs"), "fn main() {}\n").unwrap();
        commit_all(&repo, "Ada", "first");

        let stats = scan(&folder.join("app")).unwrap();
        assert_eq!(
            stats.languages.get("Rust"),
            Some(&Tally { lines: 1, files: 1 })
        );
        let contributors = stats.contributors.expect("inside a git repository");
        assert_eq!(contributors.get("Ada"), Some(&Tally { lines: 1, files: 1 }));
        assert_eq!(contributors.get(NOT_COMMITTED), None);

        fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn git_decides_which_files_count() {
        let folder = temp_folder("which-files");
        let repo = Repository::init(&folder).unwrap();
        fs::write(folder.join(".gitignore"), "build/\n").unwrap();
        fs::create_dir_all(folder.join(".config")).unwrap();
        fs::write(folder.join(".config/settings.py"), "a = 1\n").unwrap();
        fs::write(folder.join("gone.py"), "b = 2\n").unwrap();
        commit_all(&repo, "Ada", "first");
        // Tracked although .gitignore matches it, as `git add -f` does.
        fs::create_dir_all(folder.join("build")).unwrap();
        fs::write(folder.join("build/generated.js"), "x\ny\n").unwrap();
        let mut index = repo.index().unwrap();
        index.add_path(Path::new("build/generated.js")).unwrap();
        index.write().unwrap();
        commit_index(&repo, "Grace", "second");

        // Ignored and untracked; tracked and deleted; new and not ignored.
        fs::write(folder.join("build/bundle.js"), "1\n2\n3\n").unwrap();
        fs::remove_file(folder.join("gone.py")).unwrap();
        fs::write(folder.join("new.py"), "c = 3\n").unwrap();

        let stats = scan(&folder).unwrap();
        assert_eq!(
            stats.languages.get("JavaScript"),
            Some(&Tally { lines: 2, files: 1 }),
            "the tracked file counts, the ignored one does not"
        );
        assert_eq!(
            stats.languages.get("Python"),
            Some(&Tally { lines: 2, files: 2 }),
            "the hidden tracked file and the new file count, the deleted one does not"
        );
        let contributors = stats.contributors.expect("inside a git repository");
        assert_eq!(contributors.get("Ada"), Some(&Tally { lines: 1, files: 1 }));
        assert_eq!(
            contributors.get("Grace"),
            Some(&Tally { lines: 2, files: 1 })
        );
        assert_eq!(
            contributors.get(NOT_COMMITTED),
            Some(&Tally { lines: 1, files: 1 })
        );

        fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn a_file_that_replaced_a_committed_folder_is_new() {
        let folder = temp_folder("replaced");
        let repo = Repository::init(&folder).unwrap();
        fs::create_dir_all(folder.join("gen.rs")).unwrap();
        fs::write(folder.join("gen.rs/inner.rs"), "fn a() {}\n").unwrap();
        commit_all(&repo, "Ada", "first");

        fs::remove_dir_all(folder.join("gen.rs")).unwrap();
        fs::write(folder.join("gen.rs"), "fn b() {}\nfn c() {}\n").unwrap();

        let stats = scan(&folder).unwrap();
        let contributors = stats.contributors.expect("inside a git repository");
        assert_eq!(contributors.get("Ada"), None);
        assert_eq!(
            contributors.get(NOT_COMMITTED),
            Some(&Tally { lines: 2, files: 1 })
        );

        fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn a_file_removed_from_the_index_but_kept_on_disk_keeps_its_author() {
        let folder = temp_folder("rm-cached");
        let repo = Repository::init(&folder).unwrap();
        fs::write(folder.join("keep.go"), "package a\nfunc A() {}\n").unwrap();
        commit_all(&repo, "Ada", "first");

        // `git rm --cached keep.go`: out of the index, still on disk.
        let mut index = repo.index().unwrap();
        index.remove_path(Path::new("keep.go")).unwrap();
        index.write().unwrap();

        let stats = scan(&folder).unwrap();
        let contributors = stats.contributors.expect("inside a git repository");
        assert_eq!(contributors.get("Ada"), Some(&Tally { lines: 2, files: 1 }));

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
    fn a_file_with_a_nul_byte_is_still_blamed_line_by_line() {
        let folder = temp_folder("nul");
        let repo = Repository::init(&folder).unwrap();
        fs::write(folder.join("data.c"), b"int a;\n\0\nint b;\n").unwrap();
        commit_all(&repo, "Ada", "first");
        fs::write(folder.join("data.c"), b"int a;\n\0\nint b;\nint c;\n").unwrap();

        let stats = scan(&folder).unwrap();
        let contributors = stats.contributors.expect("inside a git repository");
        assert_eq!(contributors.get("Ada"), Some(&Tally { lines: 3, files: 1 }));
        assert_eq!(
            contributors.get(NOT_COMMITTED),
            Some(&Tally { lines: 1, files: 1 })
        );

        fs::remove_dir_all(&folder).unwrap();
    }

    /// Linux file names are bytes; macOS and Windows require Unicode names.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_file_name_that_is_not_utf8_is_counted() {
        use std::ffi::OsStr;
        use std::os::unix::ffi::OsStrExt;

        let folder = temp_folder("latin1-name");
        let repo = Repository::init(&folder).unwrap();
        fs::write(
            folder.join(OsStr::from_bytes(b"caf\xe9.rs")),
            "fn main() {}\n",
        )
        .unwrap();
        commit_all(&repo, "Ada", "first");

        let stats = scan(&folder).unwrap();
        let contributors = stats.contributors.expect("inside a git repository");
        assert_eq!(contributors.get("Ada"), Some(&Tally { lines: 1, files: 1 }));

        fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn a_repository_with_no_commits_is_all_uncommitted() {
        let folder = temp_folder("unborn");
        Repository::init(&folder).unwrap();
        fs::write(folder.join("main.py"), "print(1)\nprint(2)\n").unwrap();

        let stats = scan(&folder).unwrap();
        let contributors = stats.contributors.expect("inside a git repository");
        assert_eq!(
            contributors.get(NOT_COMMITTED),
            Some(&Tally { lines: 2, files: 1 })
        );
        assert_eq!(contributors.len(), 1);

        fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn a_folder_outside_the_working_folder_is_not_a_repository() {
        // `git init --separate-git-dir`: the git directory and the working
        // folder are in different places.
        let folder = temp_folder("separate");
        let git_dir = folder.join("git-dir");
        let work = folder.join("work");
        fs::create_dir_all(&work).unwrap();
        Repository::init_opts(
            &git_dir,
            RepositoryInitOptions::new()
                .workdir_path(&work)
                .no_dotgit_dir(true),
        )
        .unwrap();
        fs::write(git_dir.join("notes.py"), "x = 1\n").unwrap();

        let stats = scan(&git_dir).unwrap();
        assert!(stats.contributors.is_none());
        assert_eq!(
            stats.languages.get("Python"),
            Some(&Tally { lines: 1, files: 1 })
        );

        fs::remove_dir_all(&folder).unwrap();
    }
}
