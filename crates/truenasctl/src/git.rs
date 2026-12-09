//! Read-only access to a git repository: the YAML files of a directory as they were at a ref.
//!
//! The only module that names `gix`.

use std::path::{Path, PathBuf};

use gix::{ObjectId, Repository, bstr::ByteSlice, refs::TargetRef};

/// The YAML files of a directory at a commit.
#[derive(Debug)]
pub struct Base {
    /// The ref as resolved, e.g. `origin/main`, `main`, `HEAD` or the commit id given.
    pub reference: String,
    /// The commit's hex id.
    pub commit: String,
    /// `(repository-relative path, text)` per file, sorted by path.
    pub files: Vec<(String, String)>,
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("{} is not inside a git repository; --base needs one", .0.display())]
    NotARepository(PathBuf),
    #[error("no origin/HEAD, origin/main, origin/master, main or master; pass --base=REF")]
    NoDefaultBranch,
    #[error("no ref or commit {0} in the repository; --base takes a ref name or a full commit id")]
    RefNotFound(String),
    #[error("git: {0}")]
    Git(String),
}

/// Branches tried in order when `--base` has no value and `origin/HEAD` is absent.
const DEFAULT_BRANCHES: [&str; 4] = ["origin/main", "origin/master", "main", "master"];

/// Read the `.yaml`/`.yml` files under `dir` as committed at `base` (default: the remote's
/// default branch) in the repository that contains `dir`. Directories whose name starts with `.`
/// below `dir` are skipped, as `manifests::load_dir` skips them in the working tree.
pub fn read_base(dir: &Path, base: Option<&str>) -> Result<Base, Error> {
    let repo = gix::discover(dir).map_err(|e| {
        use gix::discover::upwards::Error as Upwards;
        match e.downcast_any_ref::<Upwards>() {
            // An untrusted repository was found; its message says why it was refused.
            Some(Upwards::NoTrustedGitRepository { .. }) | None => git(e),
            Some(_) => Error::NotARepository(dir.to_path_buf()),
        }
    })?;
    let subpath = subpath(&repo, dir)?;
    let (reference, id) = match base {
        Some(name) => (
            name.to_owned(),
            resolve(&repo, name)?.ok_or_else(|| Error::RefNotFound(name.to_owned()))?,
        ),
        None => default_branch(&repo)?,
    };
    let commit = repo
        .find_object(id)
        .and_then(|o| o.peel_to_commit())
        .map_err(git)?;
    let tree = commit.tree().map_err(git)?;
    let mut recorder = gix::traverse::tree::Recorder::default();
    tree.traverse().breadthfirst(&mut recorder).map_err(git)?;

    let mut files = Vec::new();
    for entry in recorder.records {
        if !entry.mode.is_blob() {
            continue;
        }
        let path = entry
            .filepath
            .to_str()
            .map_err(|_| Error::Git(format!("non-UTF-8 path {}", entry.filepath)))?;
        if !in_scope(&subpath, Path::new(path)) {
            continue;
        }
        let blob = repo.find_object(entry.oid).map_err(git)?;
        let text = String::from_utf8(blob.detach().data)
            .map_err(|_| Error::Git(format!("{path} at {reference} is not UTF-8")))?;
        files.push((path.to_owned(), text));
    }
    files.sort();
    Ok(Base {
        reference,
        commit: commit.id.to_string(),
        files,
    })
}

fn git(e: impl std::fmt::Display) -> Error {
    Error::Git(e.to_string())
}

/// `dir` relative to the repository's working directory.
fn subpath(repo: &Repository, dir: &Path) -> Result<PathBuf, Error> {
    let workdir = repo
        .workdir()
        .ok_or_else(|| Error::Git("the repository has no working tree".to_owned()))?;
    let io = |e: std::io::Error| Error::Git(format!("{}: {e}", dir.display()));
    let dir = dir.canonicalize().map_err(io)?;
    let workdir = workdir.canonicalize().map_err(io)?;
    dir.strip_prefix(&workdir)
        .map(Path::to_path_buf)
        .map_err(|_| Error::Git(format!("{} is not in the working tree", dir.display())))
}

/// A YAML file under `subpath`, with no directory between them whose name starts with `.`.
fn in_scope(subpath: &Path, path: &Path) -> bool {
    let Ok(rest) = path.strip_prefix(subpath) else {
        return false;
    };
    let mut dirs = rest.parent().into_iter().flat_map(Path::components);
    !dirs.any(|c| c.as_os_str().as_encoded_bytes().starts_with(b"."))
        && matches!(
            path.extension().and_then(|e| e.to_str()),
            Some("yaml" | "yml")
        )
}

/// The object a ref name or a full hex commit id points at; `None` if neither exists.
fn resolve(repo: &Repository, name: &str) -> Result<Option<ObjectId>, Error> {
    if let Some(id) = peel_ref(repo, name)? {
        return Ok(Some(id));
    }
    let Ok(id) = ObjectId::from_hex(name.as_bytes()) else {
        return Ok(None);
    };
    Ok(repo.try_find_object(id).map_err(git)?.map(|o| o.id))
}

fn peel_ref(repo: &Repository, name: &str) -> Result<Option<ObjectId>, Error> {
    // A string that is not a valid ref name cannot name a ref.
    let Ok(partial) = <&gix::refs::PartialNameRef>::try_from(name) else {
        return Ok(None);
    };
    match repo.try_find_reference(partial).map_err(git)? {
        Some(mut r) => Ok(Some(r.peel_to_id().map_err(git)?.detach())),
        None => Ok(None),
    }
}

/// `origin/HEAD` (reported as the branch it points at), else the first of [`DEFAULT_BRANCHES`].
fn default_branch(repo: &Repository) -> Result<(String, ObjectId), Error> {
    if let Some(mut head) = repo
        .try_find_reference("refs/remotes/origin/HEAD")
        .map_err(git)?
    {
        let name = match head.target() {
            TargetRef::Symbolic(target) => target.shorten().to_string(),
            TargetRef::Object(_) => "origin/HEAD".to_owned(),
        };
        let id = head.peel_to_id().map_err(git)?.detach();
        return Ok((name, id));
    }
    for name in DEFAULT_BRANCHES {
        if let Some(id) = peel_ref(repo, name)? {
            return Ok((name.to_owned(), id));
        }
    }
    Err(Error::NoDefaultBranch)
}

#[cfg(test)]
mod tests {
    use std::{fs, path::Path, process::Command};

    use super::*;

    fn git(repo: &Path, args: &[&str]) -> String {
        let out = Command::new("git")
            .current_dir(repo)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            // Run from a git hook (or under GIT_DIR), these would point at the outer repository.
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .env_remove("GIT_INDEX_FILE")
            .args([
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@example.test",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .output()
            .expect("git runs");
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap().trim().to_owned()
    }

    fn write(repo: &Path, rel: &str, text: &str) {
        let path = repo.join(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    fn commit(repo: &Path, message: &str) -> String {
        git(repo, &["add", "-A"]);
        git(repo, &["commit", "-q", "-m", message]);
        git(repo, &["rev-parse", "HEAD"])
    }

    fn init() -> tempfile::TempDir {
        let d = tempfile::tempdir().unwrap();
        git(d.path(), &["init", "-q", "-b", "main"]);
        d
    }

    fn paths(base: &Base) -> Vec<&str> {
        base.files.iter().map(|(p, _)| p.as_str()).collect()
    }

    #[test]
    fn reads_yaml_under_the_subdirectory_at_the_ref() {
        let d = init();
        write(d.path(), "truenas/nas1/datasets.yaml", "kind: a\n");
        write(d.path(), "truenas/nas1/users.yml", "kind: b\n");
        write(d.path(), "truenas/nas1/notes.md", "# notes\n");
        write(d.path(), "other/x.yaml", "kind: c\n");
        let id = commit(d.path(), "one");

        let base = read_base(&d.path().join("truenas/nas1"), Some("main")).unwrap();
        assert_eq!(base.reference, "main");
        assert_eq!(base.commit, id);
        assert_eq!(
            base.files,
            vec![
                (
                    "truenas/nas1/datasets.yaml".to_owned(),
                    "kind: a\n".to_owned()
                ),
                ("truenas/nas1/users.yml".to_owned(), "kind: b\n".to_owned()),
            ]
        );
    }

    #[test]
    fn default_branch_prefers_origin_head_then_the_list() {
        let d = init();
        write(d.path(), "truenas/a.yaml", "kind: a\n");
        let id = commit(d.path(), "one");
        let dir = d.path().join("truenas");
        git(
            d.path(),
            &["update-ref", "refs/remotes/origin/main", "HEAD"],
        );
        git(
            d.path(),
            &[
                "symbolic-ref",
                "refs/remotes/origin/HEAD",
                "refs/remotes/origin/main",
            ],
        );

        let base = read_base(&dir, None).unwrap();
        assert_eq!(base.reference, "origin/main");
        assert_eq!(base.commit, id);

        git(
            d.path(),
            &["symbolic-ref", "-d", "refs/remotes/origin/HEAD"],
        );
        assert_eq!(read_base(&dir, None).unwrap().reference, "origin/main");

        git(d.path(), &["update-ref", "-d", "refs/remotes/origin/main"]);
        git(d.path(), &["branch", "-m", "main", "master"]);
        assert_eq!(read_base(&dir, None).unwrap().reference, "master");

        git(d.path(), &["branch", "-m", "master", "trunk"]);
        assert!(matches!(read_base(&dir, None), Err(Error::NoDefaultBranch)));
    }

    #[test]
    fn a_commit_id_and_head_work_as_base() {
        let d = init();
        write(d.path(), "truenas/a.yaml", "kind: a\n");
        let first = commit(d.path(), "one");
        write(d.path(), "truenas/b.yaml", "kind: b\n");
        let second = commit(d.path(), "two");
        let dir = d.path().join("truenas");

        let base = read_base(&dir, Some(&first)).unwrap();
        assert_eq!(base.reference, first);
        assert_eq!(base.commit, first);
        assert_eq!(paths(&base), ["truenas/a.yaml"]);

        let base = read_base(&dir, Some("HEAD")).unwrap();
        assert_eq!(base.reference, "HEAD");
        assert_eq!(base.commit, second);
        assert_eq!(paths(&base), ["truenas/a.yaml", "truenas/b.yaml"]);
    }

    #[test]
    fn uncommitted_and_hidden_files_are_not_in_the_base() {
        let d = init();
        write(d.path(), "truenas/a.yaml", "kind: a\n");
        write(d.path(), "truenas/.hidden/b.yaml", "kind: b\n");
        write(d.path(), ".github/ci.yaml", "on: push\n");
        commit(d.path(), "one");
        write(d.path(), "truenas/uncommitted.yaml", "kind: c\n");

        let base = read_base(d.path(), Some("main")).unwrap();
        assert_eq!(paths(&base), ["truenas/a.yaml"]);
    }

    #[test]
    fn a_directory_that_did_not_exist_yet_is_an_empty_base() {
        let d = init();
        write(d.path(), "README.md", "hello\n");
        let first = commit(d.path(), "one");
        write(d.path(), "truenas/nas1/a.yaml", "kind: a\n");
        commit(d.path(), "two");

        let base = read_base(&d.path().join("truenas/nas1"), Some(&first)).unwrap();
        assert_eq!(base.commit, first);
        assert!(base.files.is_empty());
    }

    #[test]
    fn outside_a_repository_is_an_error() {
        let d = tempfile::tempdir().unwrap();
        let err = read_base(d.path(), None).unwrap_err();
        assert!(
            matches!(&err, Error::NotARepository(p) if p == d.path()),
            "{err:?}"
        );
        assert!(err.to_string().contains("--base needs one"), "{err}");
    }

    #[test]
    fn unknown_ref_is_an_error() {
        let d = init();
        write(d.path(), "a.yaml", "kind: a\n");
        commit(d.path(), "one");

        let err = read_base(d.path(), Some("nope")).unwrap_err();
        assert!(
            matches!(&err, Error::RefNotFound(r) if r == "nope"),
            "{err:?}"
        );
        let missing = "0123456789abcdef0123456789abcdef01234567";
        let err = read_base(d.path(), Some(missing)).unwrap_err();
        assert!(
            matches!(&err, Error::RefNotFound(r) if r == missing),
            "{err:?}"
        );
    }
}
