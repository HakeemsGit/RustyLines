//! Which files belong to a git repository, and who last changed each line.

use std::collections::{HashMap, HashSet};
use std::error::Error;
use std::ffi::OsString;
use std::path::{Path, PathBuf};

use git2::{
    AttrCheckFlags, AttrValue, Config, Delta, DiffLineType, DiffOptions, ErrorCode, FileMode, Oid,
    Repository, StatusOptions, Tree,
};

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
    /// Where the file is on disk.
    pub on_disk: PathBuf,
    /// The path git knows the file by, with `/` separators.
    in_repo: PathBuf,
    history: History,
}

/// What git knows about the history of a file's lines.
enum History {
    /// Not a regular file in the last commit.
    New,
    /// A regular file in the last commit, and how the file on disk differs.
    Committed(Changes),
    /// Stored through an external filter (Git LFS, for one) that libgit2
    /// cannot run, so the lines on disk cannot be matched to the lines git
    /// stored. Holds the filter's name.
    Filtered(String),
}

/// How one file on disk differs from its last commit, by line number.
#[derive(Default)]
struct Changes {
    /// Lines of the file on disk that are not in the commit.
    added: HashSet<usize>,
    /// Lines of the committed file that are gone from the file on disk.
    deleted: HashSet<usize>,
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
    /// counts them: every file in the index, even one a `.gitignore`
    /// matches, and every new file git does not ignore. Git's own status
    /// decides, so files deleted from disk, symlinks (also where a system
    /// without symlinks checks one out as a plain file), nested repositories
    /// and submodules are left out.
    pub fn files(&self) -> Result<Vec<GitFile>, Box<dyn Error>> {
        let mut options = StatusOptions::new();
        options
            .include_unmodified(true)
            .include_untracked(true)
            .recurse_untracked_dirs(true)
            .include_ignored(false)
            .exclude_submodules(true);
        if self.is_subfolder() {
            options
                .pathspec(self.folder_in_repo.as_path())
                .disable_pathspec_match(true);
        }
        let statuses = self.repo.statuses(Some(&mut options))?;

        let head = self.head()?;
        let mut changes = match &head {
            Some(tree) => self.uncommitted_changes(tree)?,
            None => HashMap::new(),
        };
        let config = self.repo.config()?;
        let mut files = Vec::new();
        for entry in statuses.iter() {
            // The index-to-disk side is git's view of the file on disk. It is
            // missing for a file taken out of the index that git now ignores.
            let Some(disk_side) = entry.index_to_workdir() else {
                continue;
            };
            if disk_side.status() == Delta::Deleted
                || !is_regular(i32::from(disk_side.new_file().mode()))
            {
                continue;
            }
            let bytes = entry.path_bytes();
            let in_repo = path_from_git(bytes)?;
            let history = if let Some(filter) = self.external_filter(&in_repo, &config)? {
                History::Filtered(filter)
            } else if is_committed(head.as_ref(), &in_repo)? {
                History::Committed(changes.remove(bytes).unwrap_or_default())
            } else {
                History::New
            };
            files.push(GitFile {
                on_disk: self.workdir.join(&in_repo),
                in_repo,
                history,
            });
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
        let lines = count_lines(contents);
        let changes = match &file.history {
            History::Committed(changes) => changes,
            History::New => return Ok(all_lines(NOT_COMMITTED.to_string(), lines)),
            History::Filtered(filter) => {
                return Ok(all_lines(
                    format!("No line history (filter={filter})"),
                    lines,
                ));
            }
        };

        // Blame the file as committed, then walk the file on disk: a line the
        // diff marks as added is not committed yet, and every other line is
        // the next unchanged committed line, in order. (libgit2's
        // blame_buffer does this itself, but credits some unchanged lines to
        // the working copy.)
        let blame = self.repo.blame_file(&file.in_repo, None)?;
        let committed_lines: usize = blame.iter().map(|hunk| hunk.lines_in_hunk()).sum();
        if committed_lines + changes.added.len() != lines + changes.deleted.len() {
            return Err(format!(
                "git blame ({committed_lines} lines, {} deleted) and the file on disk \
                 ({lines} lines, {} added) disagree",
                changes.deleted.len(),
                changes.added.len()
            )
            .into());
        }
        let mut unchanged = (1..=committed_lines).filter(|line| !changes.deleted.contains(line));
        let mut by_author = HashMap::new();
        for line in 1..=lines {
            let author = if changes.added.contains(&line) {
                NOT_COMMITTED.to_string()
            } else {
                let committed_line = unchanged
                    .next()
                    .ok_or("git diff marks lines added that the file on disk does not have")?;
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

    fn is_subfolder(&self) -> bool {
        !self.folder_in_repo.as_os_str().is_empty()
    }

    fn head(&self) -> Result<Option<Tree<'_>>, git2::Error> {
        self.head_tree.map(|id| self.repo.find_tree(id)).transpose()
    }

    /// The lines that differ between the last commit and the files on disk,
    /// for every changed file under the folder, by repository path. One diff
    /// for the whole folder; the files on disk go through the repository's
    /// own filters first (line endings, for one), as `git diff` does.
    fn uncommitted_changes(
        &self,
        head: &Tree,
    ) -> Result<HashMap<Vec<u8>, Changes>, Box<dyn Error>> {
        let mut options = DiffOptions::new();
        options.context_lines(0).force_text(true);
        if self.is_subfolder() {
            options
                .pathspec(self.folder_in_repo.as_path())
                .disable_pathspec_match(true);
        }
        let diff = self
            .repo
            .diff_tree_to_workdir(Some(head), Some(&mut options))?;

        let mut changes: HashMap<Vec<u8>, Changes> = HashMap::new();
        diff.foreach(
            &mut |_, _| true,
            None,
            None,
            Some(&mut |delta, _, line| {
                let Some(path) = delta.new_file().path_bytes() else {
                    return true;
                };
                let file = changes.entry(path.to_vec()).or_default();
                match (line.origin_value(), line.new_lineno(), line.old_lineno()) {
                    (DiffLineType::Addition, Some(new), _) => {
                        file.added.insert(new as usize);
                    }
                    (DiffLineType::Deletion, _, Some(old)) => {
                        file.deleted.insert(old as usize);
                    }
                    _ => {}
                }
                true
            }),
        )?;
        Ok(changes)
    }

    /// The external filter git runs on this file when it is committed, when
    /// one is set for the file and configured (Git LFS sets `filter=lfs`).
    /// Git stores the filter's output, which libgit2 cannot reproduce.
    fn external_filter(&self, path: &Path, config: &Config) -> Result<Option<String>, git2::Error> {
        let value = self
            .repo
            .get_attr(path, "filter", AttrCheckFlags::default())?;
        let AttrValue::String(filter) = AttrValue::from_string(value) else {
            return Ok(None);
        };
        for step in ["clean", "process"] {
            match config.get_entry(&format!("filter.{filter}.{step}")) {
                Ok(_) => return Ok(Some(filter.to_string())),
                Err(err) if err.code() == ErrorCode::NotFound => {}
                Err(err) => return Err(err),
            }
        }
        Ok(None)
    }
}

/// Whether the last commit has a regular file at this path. A file that has
/// replaced a committed folder, symlink or submodule is new.
fn is_committed(head: Option<&Tree>, path: &Path) -> Result<bool, git2::Error> {
    let Some(tree) = head else {
        return Ok(false);
    };
    match tree.get_path(path) {
        Ok(entry) => Ok(is_regular(entry.filemode())),
        Err(err) if err.code() == ErrorCode::NotFound => Ok(false),
        Err(err) => Err(err),
    }
}

/// Whether a git file mode is a regular file (not a folder, symlink or
/// submodule).
fn is_regular(mode: i32) -> bool {
    [
        FileMode::Blob,
        FileMode::BlobGroupWritable,
        FileMode::BlobExecutable,
    ]
    .map(i32::from)
    .contains(&mode)
}

/// Every line of a file credited to one name.
fn all_lines(name: String, lines: usize) -> HashMap<String, usize> {
    let mut by_author = HashMap::new();
    if lines > 0 {
        by_author.insert(name, lines);
    }
    by_author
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

    use git2::{IndexEntry, IndexTime, Repository, RepositoryInitOptions, Signature};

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

    #[test]
    fn a_file_removed_from_the_index_and_ignored_is_not_counted() {
        let folder = temp_folder("rm-cached-ignored");
        let repo = Repository::init(&folder).unwrap();
        fs::write(folder.join("secret.py"), "k = 1\nv = 2\n").unwrap();
        fs::write(folder.join("app.py"), "x = 1\n").unwrap();
        commit_all(&repo, "Ada", "first");

        // `git rm --cached secret.py`, then ignore it.
        fs::write(folder.join(".gitignore"), "secret.py\n").unwrap();
        let mut index = repo.index().unwrap();
        index.remove_path(Path::new("secret.py")).unwrap();
        index.write().unwrap();

        let stats = scan(&folder).unwrap();
        assert_eq!(
            stats.languages.get("Python"),
            Some(&Tally { lines: 1, files: 1 })
        );
        let contributors = stats.contributors.expect("inside a git repository");
        assert_eq!(contributors.get("Ada"), Some(&Tally { lines: 1, files: 1 }));

        fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn a_symlink_checked_out_as_a_plain_file_is_not_counted() {
        // Git on Windows without symlink support checks a committed symlink
        // out as a plain file that holds the link's target.
        let folder = temp_folder("symlink-as-file");
        let repo = Repository::init(&folder).unwrap();
        repo.config()
            .unwrap()
            .set_bool("core.symlinks", false)
            .unwrap();
        fs::create_dir_all(folder.join("src")).unwrap();
        fs::write(folder.join("src/lib.rs"), "fn a() {}\n").unwrap();
        fs::write(folder.join("alias.rs"), "src/lib.rs").unwrap();
        let mut index = repo.index().unwrap();
        index.add_path(Path::new("src/lib.rs")).unwrap();
        index
            .add(&IndexEntry {
                ctime: IndexTime::new(0, 0),
                mtime: IndexTime::new(0, 0),
                dev: 0,
                ino: 0,
                mode: 0o120000,
                uid: 0,
                gid: 0,
                file_size: 10,
                id: repo.blob(b"src/lib.rs").unwrap(),
                flags: 0,
                flags_extended: 0,
                path: b"alias.rs".to_vec(),
            })
            .unwrap();
        index.write().unwrap();
        commit_index(&repo, "Ada", "first");

        let stats = scan(&folder).unwrap();
        assert_eq!(
            stats.languages.get("Rust"),
            Some(&Tally { lines: 1, files: 1 }),
            "src/lib.rs counts, the symlink does not"
        );
        let contributors = stats.contributors.expect("inside a git repository");
        assert_eq!(contributors.get(NOT_COMMITTED), None);

        fs::remove_dir_all(&folder).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn a_folder_replaced_by_a_symlink_is_not_followed() {
        let folder = temp_folder("dir-symlink");
        let repo = Repository::init(&folder).unwrap();
        fs::create_dir_all(folder.join("dir")).unwrap();
        fs::write(folder.join("dir/a.rs"), "fn a() {}\n").unwrap();
        commit_all(&repo, "Ada", "first");

        fs::remove_dir_all(folder.join("dir")).unwrap();
        fs::create_dir_all(folder.join("other")).unwrap();
        fs::write(folder.join("other/a.rs"), "1\n2\n3\n").unwrap();
        std::os::unix::fs::symlink("other", folder.join("dir")).unwrap();

        let stats = scan(&folder).unwrap();
        assert_eq!(
            stats.languages.get("Rust"),
            Some(&Tally { lines: 3, files: 1 }),
            "other/a.rs once, and not again through dir"
        );
        let contributors = stats.contributors.expect("inside a git repository");
        assert_eq!(contributors.get("Ada"), None);
        assert_eq!(
            contributors.get(NOT_COMMITTED),
            Some(&Tally { lines: 3, files: 1 })
        );

        fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn a_nested_repository_is_not_counted() {
        let folder = temp_folder("nested");
        let repo = Repository::init(&folder).unwrap();
        fs::write(folder.join("main.py"), "x = 1\n").unwrap();
        commit_all(&repo, "Ada", "first");
        let nested = folder.join("vendor/lib");
        fs::create_dir_all(&nested).unwrap();
        Repository::init(&nested).unwrap();
        fs::write(nested.join("lib.py"), "y = 2\nz = 3\n").unwrap();

        let stats = scan(&folder).unwrap();
        assert_eq!(
            stats.languages.get("Python"),
            Some(&Tally { lines: 1, files: 1 })
        );

        fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn an_empty_committed_file_has_no_lines() {
        let folder = temp_folder("empty");
        let repo = Repository::init(&folder).unwrap();
        fs::write(folder.join("empty.rs"), "").unwrap();
        fs::write(folder.join("one.rs"), "fn a() {}\n").unwrap();
        commit_all(&repo, "Ada", "first");

        let stats = scan(&folder).unwrap();
        assert_eq!(
            stats.languages.get("Rust"),
            Some(&Tally { lines: 1, files: 2 })
        );
        let contributors = stats.contributors.expect("inside a git repository");
        assert_eq!(contributors.get("Ada"), Some(&Tally { lines: 1, files: 1 }));
        assert_eq!(contributors.len(), 1);

        fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn a_file_stored_through_an_external_filter_has_no_line_history() {
        // As Git LFS sets it up. Git stores what the filter makes of the file
        // (for LFS, a short pointer), so its lines on disk have no history.
        let folder = temp_folder("filter");
        let repo = Repository::init(&folder).unwrap();
        repo.config()
            .unwrap()
            .set_str("filter.lfs.clean", "git-lfs clean -- %f")
            .unwrap();
        fs::write(folder.join(".gitattributes"), "*.sql filter=lfs\n").unwrap();
        fs::write(folder.join("dump.sql"), "a;\nb;\nc;\n").unwrap();
        fs::write(folder.join("app.py"), "x = 1\n").unwrap();
        commit_all(&repo, "Ada", "first");

        let stats = scan(&folder).unwrap();
        let contributors = stats.contributors.expect("inside a git repository");
        assert_eq!(
            contributors.get("No line history (filter=lfs)"),
            Some(&Tally { lines: 3, files: 1 })
        );
        assert_eq!(contributors.get("Ada"), Some(&Tally { lines: 1, files: 1 }));

        fs::remove_dir_all(&folder).unwrap();
    }
}
