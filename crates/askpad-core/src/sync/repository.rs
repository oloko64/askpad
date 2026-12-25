//! What can be pulled and pushed, and doing it. Nothing here runs by itself.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::Path,
};

use super::{
    files::{IGNORE_FILE, complete_ignore_file, is_private, is_shared},
    git::{Error, Git, Result, has_login},
    leaks::{Finding, scan},
};
use crate::{library::resolved, storage::COLLECTION_FILE};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Status {
    NoRepository,
    /// Why this repository cannot be used by askpad.
    Unavailable(String),
    Ready(Box<Repository>),
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Repository {
    pub branch: String,
    pub remote: Option<String>,
    /// Files with changes that a push includes.
    pub changed: Vec<String>,
    /// Files with changes that a push leaves out.
    pub others: Vec<String>,
    /// Collections that are a repository of their own.
    pub nested: Vec<String>,
    /// Files that can hold secrets, but that Git shares already.
    pub private: Vec<String>,
    /// Commits that are not on the remote.
    pub ahead: usize,
    /// Commits that are only on the remote.
    pub behind: usize,
    /// Files with changes that are not committed, and that also changed on the remote.
    pub overlap: Vec<String>,
    /// Whether Git knows a name and an email address for commits.
    pub has_identity: bool,
    pub head: Option<String>,
    pub remote_head: Option<String>,
    remote_branch: String,
}

impl Repository {
    pub fn has_something_to_push(&self) -> bool {
        self.ahead > 0 || !self.changed.is_empty()
    }
}

#[derive(Debug, Clone, Default)]
pub struct Review {
    pub findings: Vec<Finding>,
    pub message: String,
}

/// A line of `git status`.
struct Change {
    code: String,
    path: String,
}

pub fn status(folder: &Path, is_quiet: bool) -> Result<Status> {
    let git = Git::new(folder, is_quiet);
    if !folder.is_dir() {
        return Ok(Status::NoRepository);
    }
    git.check_version()?;
    let unavailable = |text: &str| Ok(Status::Unavailable(text.to_owned()));
    let top = git.try_run(&["rev-parse", "--show-toplevel"], &[])?;
    if !top.is_success {
        return if top.stderr.contains("not a git repository") {
            Ok(Status::NoRepository)
        } else {
            unavailable(top.stderr.trim())
        };
    }
    if resolved(Path::new(&top.text())) != resolved(folder) {
        return unavailable(&format!(
            "The folder is inside of another Git repository, {}",
            top.text()
        ));
    }
    let Some(branch) = git.ask(&["symbolic-ref", "--quiet", "--short", "HEAD"])? else {
        return unavailable("No branch is checked out");
    };
    for name in [
        "MERGE_HEAD",
        "CHERRY_PICK_HEAD",
        "rebase-merge",
        "rebase-apply",
    ] {
        let path = git.run(&["rev-parse", "--git-path", name])?.text();
        if folder.join(path).exists() {
            return unavailable("A merge is not finished. Finish it with a Git tool");
        }
    }
    let changes = changes(&git)?;
    let remote = remote(&git, &branch)?;
    let remote_branch = git
        .ask(&["config", &format!("branch.{branch}.merge")])?
        .and_then(|name| name.strip_prefix("refs/heads/").map(str::to_owned))
        .unwrap_or_else(|| branch.clone());
    let commit = |name: &str| git.ask(&["rev-parse", "--verify", "--quiet", name]);
    let head = commit("HEAD")?;
    let remote_head = match &remote {
        Some(remote) => commit(&format!("refs/remotes/{remote}/{remote_branch}"))?,
        None => None,
    };
    let (ahead, behind) = count(&git, head.as_deref(), remote_head.as_deref())?;
    let overlap = if behind > 0 {
        let incoming = incoming(&git, head.as_deref(), remote_head.as_deref())?;
        let paths = changes.iter().map(|change| &change.path);
        paths
            .filter(|path| incoming.contains(*path))
            .cloned()
            .collect()
    } else {
        Vec::new()
    };
    let tracked = git.run(&["ls-files", "-z"])?.entries();
    let mut repository = Repository {
        has_identity: git.ask(&["config", "user.name"])?.is_some()
            && git.ask(&["config", "user.email"])?.is_some(),
        private: tracked
            .into_iter()
            .filter(|path| is_private(path))
            .collect(),
        branch,
        remote,
        ahead,
        behind,
        overlap,
        head,
        remote_head,
        remote_branch,
        ..Repository::default()
    };
    for Change { path, .. } in changes {
        if is_shared(&path) {
            repository.changed.push(path);
        } else if path.ends_with('/') && folder.join(&path).join(COLLECTION_FILE).is_file() {
            repository
                .nested
                .push(path.trim_end_matches('/').to_owned());
        } else {
            repository.others.push(path);
        }
    }
    Ok(Status::Ready(Box::new(repository)))
}

fn ready(folder: &Path) -> Result<Repository> {
    match status(folder, false)? {
        Status::Ready(repository) => Ok(*repository),
        Status::NoRepository => Err(Error::Other("The folder has no Git repository".into())),
        Status::Unavailable(reason) => Err(Error::Other(reason)),
    }
}

fn changes(git: &Git) -> Result<Vec<Change>> {
    let args = [
        "status",
        "--porcelain=v1",
        "-z",
        "--untracked-files=all",
        "--no-renames",
    ];
    let entries = git.run(&args)?.entries().into_iter();
    Ok(entries
        .filter_map(|entry| {
            let (code, path) = entry.split_at_checked(3)?;
            Some(Change {
                code: code.trim_end().to_owned(),
                path: path.to_owned(),
            })
        })
        .collect())
}

fn remote(git: &Git, branch: &str) -> Result<Option<String>> {
    let remotes = git.run(&["remote"])?.text();
    let remotes: Vec<_> = remotes.lines().collect();
    let configured = git.ask(&["config", &format!("branch.{branch}.remote")])?;
    Ok(configured
        .filter(|name| remotes.contains(&name.as_str()))
        .or_else(|| {
            let is_origin = |name: &&&str| **name == "origin";
            let found = remotes.iter().find(is_origin).or(remotes.first());
            found.map(|name| (*name).to_owned())
        }))
}

fn count(git: &Git, head: Option<&str>, remote: Option<&str>) -> Result<(usize, usize)> {
    let number = |text: &str| text.trim().parse().unwrap_or(0);
    let all = |commit: &str| -> Result<usize> {
        Ok(number(&git.run(&["rev-list", "--count", commit])?.text()))
    };
    Ok(match (head, remote) {
        (None, None) => (0, 0),
        (Some(head), None) => (all(head)?, 0),
        (None, Some(remote)) => (0, all(remote)?),
        (Some(head), Some(remote)) => {
            let range = format!("{head}...{remote}");
            let text = git
                .run(&["rev-list", "--left-right", "--count", &range])?
                .text();
            let (ahead, behind) = text.split_once('\t').unwrap_or_default();
            (number(ahead), number(behind))
        }
    })
}

/// Files that a pull would change.
fn incoming(git: &Git, head: Option<&str>, remote: Option<&str>) -> Result<BTreeSet<String>> {
    let Some(remote) = remote else {
        return Ok(BTreeSet::new());
    };
    let output = match head {
        Some(head) => {
            let range = format!("{head}...{remote}");
            git.run(&["diff", "--name-only", "-z", "--no-renames", &range])?
        }
        None => git.run(&["ls-tree", "-r", "-z", "--name-only", remote])?,
    };
    Ok(output.entries().into_iter().collect())
}

/// Asks the remote for news. This changes no file of a collection.
pub fn fetch(folder: &Path, is_quiet: bool) -> Result<()> {
    let git = Git::new(folder, is_quiet);
    let branch = git.ask(&["symbolic-ref", "--quiet", "--short", "HEAD"])?;
    if let Some(remote) = remote(&git, &branch.unwrap_or_default())? {
        git.run(&["fetch", "--quiet", &remote])?;
    }
    Ok(())
}

fn check_address(address: &str) -> Result<()> {
    if address.is_empty() || address.starts_with('-') || address.contains(char::is_whitespace) {
        return Err(Error::Other("This is not the address of a remote".into()));
    }
    if has_login(address) {
        return Err(Error::Other(
            "The address contains a login, which Git would store in plain text. \
             Leave it out, Git asks for it or uses the one it knows"
                .into(),
        ));
    }
    Ok(())
}

/// The main branch of a remote. `None` if it is empty.
fn default_branch(git: &Git, address: &str) -> Result<Option<String>> {
    let text = git
        .run(&["ls-remote", "--symref", "--", address, "HEAD"])?
        .text();
    Ok(text.lines().find_map(|line| {
        let name = line.strip_prefix("ref: refs/heads/")?;
        Some(name.split('\t').next()?.to_owned())
    }))
}

/// Creates a repository in the folder.
pub fn start(folder: &Path, address: Option<&str>) -> Result<()> {
    fs::create_dir_all(folder).map_err(|error| Error::Other(error.to_string()))?;
    let git = Git::new(folder, false);
    git.check_version()?;
    if status(folder, false)? != Status::NoRepository {
        return Err(Error::Other(
            "The folder has a Git repository already".into(),
        ));
    }
    let mut branch = None;
    if let Some(address) = address {
        check_address(address)?;
        // Before anything is created, so a typing error leaves nothing behind.
        branch = default_branch(&git, address)?;
    }
    let branch = branch.unwrap_or_else(|| "main".into());
    git.run(&["init", "--quiet", "-b", &branch])?;
    if let Some(address) = address {
        git.run(&["remote", "add", "--", "origin", address])?;
        fetch(folder, false)?;
    }
    if ready(folder)?.remote_head.is_none() {
        // Otherwise the remote can have such a file, and both would conflict.
        complete_ignore_file(folder).map_err(|error| Error::Other(error.to_string()))?;
    }
    Ok(())
}

pub fn add_remote(folder: &Path, address: &str) -> Result<()> {
    check_address(address)?;
    let git = Git::new(folder, false);
    default_branch(&git, address)?;
    git.run(&["remote", "add", "--", "origin", address])?;
    fetch(folder, false)
}

/// Sets the author of commits, only for this repository.
pub fn set_identity(folder: &Path, name: &str, email: &str) -> Result<()> {
    let git = Git::new(folder, false);
    git.run(&["config", "--local", "user.name", name])?;
    git.run(&["config", "--local", "user.email", email])?;
    Ok(())
}

/// Takes over the changes of the remote. Nothing is changed if there is a conflict.
pub fn pull(folder: &Path) -> Result<()> {
    fetch(folder, false)?;
    let repository = ready(folder)?;
    let Some(remote) = repository.remote_head.filter(|_| repository.behind > 0) else {
        return Ok(());
    };
    if !repository.overlap.is_empty() {
        return Err(Error::Conflict(repository.overlap));
    }
    let git = Git::new(folder, false);
    if repository.ahead == 0 {
        git.run(&["merge", "--quiet", "--ff-only", &remote])?;
        return Ok(());
    }
    let merged = git.try_run(
        &["merge", "--quiet", "--no-ff", "--no-commit", &remote],
        &[],
    )?;
    let abort = || git.run(&["merge", "--abort"]);
    if !merged.is_success {
        let files = git
            .run(&["diff", "--name-only", "-z", "--diff-filter=U"])?
            .entries();
        if files.is_empty() {
            let _ = abort();
            let text = merged.stderr.trim();
            return Err(Error::Other(if text.is_empty() {
                merged.text()
            } else {
                text.to_owned()
            }));
        }
        abort()?;
        return Err(Error::Conflict(files));
    }
    // Git joins lines without knowing JSON, which can leave out a comma.
    let staged = git
        .run(&["diff", "--cached", "--name-only", "-z", "--no-renames"])?
        .entries();
    let broken: Vec<_> = staged
        .into_iter()
        .filter(|path| is_shared(path) && path != IGNORE_FILE)
        .filter(|path| {
            fs::read_to_string(folder.join(path))
                .is_ok_and(|text| serde_json::from_str::<serde::de::IgnoredAny>(&text).is_err())
        })
        .collect();
    if !broken.is_empty() {
        abort()?;
        return Err(Error::Conflict(broken));
    }
    if let Err(error) = git.run(&["commit", "--quiet", "--no-edit"]) {
        abort()?;
        return Err(error);
    }
    Ok(())
}

/// What the user should know before a push.
pub fn review(folder: &Path) -> Result<Review> {
    let repository = ready(folder)?;
    let git = Git::new(folder, false);
    let mut findings = Vec::new();
    let known = known_findings(&git, &repository, &repository.changed)?;
    for path in &repository.changed {
        add_new(&mut findings, current(folder, path), &known);
    }
    let outgoing = outgoing(&git, folder, &repository)?;
    add_new(&mut findings, outgoing, &[]);
    Ok(Review {
        findings,
        message: message(folder, &repository.changed),
    })
}

/// Commits the changed files of the collections and pushes. Everything that looks
/// like a secret must be in `accepted`, or nothing is pushed.
pub fn push(folder: &Path, message: &str, accepted: &[Finding]) -> Result<()> {
    if ready(folder)?.behind > 0 {
        return Err(Error::Rejected);
    }
    if !scan("message", message).is_empty() {
        return Err(Error::Other(
            "The message contains something that looks like a secret".into(),
        ));
    }
    complete_ignore_file(folder).map_err(|error| Error::Other(error.to_string()))?;
    let git = Git::new(folder, false);
    commit(&git, message)?;
    let repository = ready(folder)?;
    let is_accepted = |finding: &Finding| accepted.iter().any(|known| known.is_same(finding));
    if !outgoing(&git, folder, &repository)?.iter().all(is_accepted) {
        return Err(Error::NotReviewed);
    }
    let (Some(remote), Some(head)) = (&repository.remote, &repository.head) else {
        return Err(Error::Other("There is nothing to push".into()));
    };
    let branch = format!("refs/heads/{}", repository.remote_branch);
    // Not `HEAD`, which another program could move after the check.
    git.run(&["push", "--quiet", remote, &format!("{head}:{branch}")])?;
    // So that `git pull` works in a terminal as well.
    let setting = |name: &str| format!("branch.{}.{name}", repository.branch);
    if git.ask(&["config", &setting("merge")])?.is_none() {
        git.run(&["config", "--local", &setting("remote"), remote])?;
        git.run(&["config", "--local", &setting("merge"), &branch])?;
    }
    Ok(())
}

fn commit(git: &Git, message: &str) -> Result<()> {
    // Files that are gone from the index already cannot be added again.
    let changed = changes(git)?.into_iter();
    let changed = changed.filter(|change| is_shared(&change.path) && change.code != "D");
    let changed: Vec<_> = changed.map(|change| change.path).collect();
    let from_input = ["--pathspec-from-file=-", "--pathspec-file-nul"];
    if !changed.is_empty() {
        let args = ["add", "--all", from_input[0], from_input[1]];
        git.run_with(&args, changed.join("\0").as_bytes())?;
    }
    let staged = git.run(&["diff", "--cached", "--name-only", "-z", "--no-renames"])?;
    let staged = staged.entries().into_iter();
    let staged: Vec<_> = staged.filter(|path| is_shared(path)).collect();
    if staged.is_empty() {
        return Ok(());
    }
    // `--only` leaves out what was staged with another tool.
    let args = [
        "commit",
        "--quiet",
        "--only",
        "-m",
        message,
        from_input[0],
        from_input[1],
    ];
    git.run_with(&args, staged.join("\0").as_bytes())?;
    Ok(())
}

/// Files that can hold secrets stay on this computer, but are no longer shared.
pub fn stop_sharing_private(folder: &Path) -> Result<()> {
    let git = Git::new(folder, false);
    let private = ready(folder)?.private;
    if private.is_empty() {
        return Ok(());
    }
    if git.ask(&["diff", "--cached", "--quiet"])?.is_none() {
        return Err(Error::Other(
            "Other files are staged. Commit them with a Git tool first".into(),
        ));
    }
    complete_ignore_file(folder).map_err(|error| Error::Other(error.to_string()))?;
    git.run_with(
        &[
            "rm",
            "--quiet",
            "--cached",
            "--pathspec-from-file=-",
            "--pathspec-file-nul",
        ],
        private.join("\0").as_bytes(),
    )?;
    git.run(&[
        "commit",
        "--quiet",
        "-m",
        "Stop sharing files that can hold secrets",
    ])?;
    Ok(())
}

fn current(folder: &Path, path: &str) -> Vec<Finding> {
    fs::read(folder.join(path)).map_or_else(
        |_| Vec::new(),
        |data| scan(path, &String::from_utf8_lossy(&data)),
    )
}

fn add_new(findings: &mut Vec<Finding>, found: Vec<Finding>, known: &[Finding]) {
    for finding in found {
        let is_same = |other: &Finding| other.is_same(&finding);
        if !known.iter().any(is_same) && !findings.iter().any(is_same) {
            findings.push(finding);
        }
    }
}

/// What the remote has already does not need a question again.
fn known_findings(git: &Git, repository: &Repository, paths: &[String]) -> Result<Vec<Finding>> {
    let Some(remote) = &repository.remote_head else {
        return Ok(Vec::new());
    };
    let names = paths.iter().map(|path| format!("{remote}:{path}"));
    let blobs = blobs(git, &names.collect::<Vec<_>>())?;
    Ok(paths
        .iter()
        .zip(blobs)
        .filter_map(|(path, blob)| Some(scan(path, &blob?)))
        .flatten()
        .collect())
}

/// Checks every version of every file in the commits that are not pushed yet.
fn outgoing(git: &Git, folder: &Path, repository: &Repository) -> Result<Vec<Finding>> {
    let Some(head) = &repository.head else {
        return Ok(Vec::new());
    };
    let mut args = vec!["rev-list", "--objects", head, "--not"];
    let remotes = repository
        .remote
        .as_ref()
        .map(|remote| format!("--remotes={remote}"));
    args.extend(remotes.as_deref());
    let objects = git.run(&args)?.text();
    let (names, paths): (Vec<_>, Vec<_>) = objects
        .lines()
        .filter_map(|line| line.split_once(' '))
        .filter(|(_, path)| !path.is_empty())
        .map(|(name, path)| (name.to_owned(), path.to_owned()))
        .unzip();
    let blobs = blobs(git, &names)?;
    let known = known_findings(git, repository, &paths)?;
    let mut now: BTreeMap<String, Vec<Finding>> = BTreeMap::new();
    let mut findings = Vec::new();
    for (path, blob) in paths.iter().zip(blobs) {
        let Some(text) = blob else { continue };
        let mut found = scan(path, &text);
        if found.is_empty() {
            continue;
        }
        let now = now
            .entry(path.clone())
            .or_insert_with(|| current(folder, path));
        for finding in &mut found {
            finding.is_old = !now.iter().any(|other| other.is_same(finding));
        }
        add_new(&mut findings, found, &known);
    }
    Ok(findings)
}

/// Reads files out of commits. `None` for folders and for what does not exist.
fn blobs(git: &Git, names: &[String]) -> Result<Vec<Option<String>>> {
    if names.is_empty() {
        return Ok(Vec::new());
    }
    let mut input = names.join("\n");
    input.push('\n');
    let output = git.run_with(&["cat-file", "--batch"], input.as_bytes())?;
    let mut rest = output.stdout.as_slice();
    let mut found = Vec::new();
    for _ in names {
        let damaged = || Error::Other("Git gave an answer that askpad does not know".into());
        let end = rest.iter().position(|byte| *byte == b'\n');
        let (header, after) = rest.split_at(end.ok_or_else(damaged)?);
        rest = &after[1..];
        let header = String::from_utf8_lossy(header).into_owned();
        if header.ends_with(" missing") {
            found.push(None);
            continue;
        }
        let mut parts = header.rsplit(' ');
        let size: usize = parts
            .next()
            .and_then(|size| size.parse().ok())
            .ok_or_else(damaged)?;
        let is_file = parts.next() == Some("blob");
        let content = rest.get(..size).ok_or_else(damaged)?;
        found.push(is_file.then(|| String::from_utf8_lossy(content).into_owned()));
        rest = rest.get(size + 1..).ok_or_else(damaged)?;
    }
    Ok(found)
}

/// Such as "Update 3 files in My API".
fn message(folder: &Path, changed: &[String]) -> String {
    let collections: BTreeSet<_> = changed
        .iter()
        .filter_map(|path| Some(path.split_once('/')?.0))
        .collect();
    let mut collections = collections.into_iter();
    match (collections.next(), collections.len()) {
        (None, _) => "Update the ignore rules".into(),
        (Some(root), 0) => {
            #[derive(serde::Deserialize)]
            struct Named {
                name: String,
            }
            let text = fs::read_to_string(folder.join(root).join(COLLECTION_FILE));
            let named = text
                .ok()
                .and_then(|text| serde_json::from_str::<Named>(&text).ok());
            let name = named.map_or_else(|| root.to_owned(), |named| named.name);
            let is_inside = |path: &&String| path.contains('/');
            match changed.iter().filter(is_inside).count() {
                1 => format!("Update {name}"),
                count => format!("Update {count} files in {name}"),
            }
        }
        (Some(_), more) => format!("Update {} collections", more + 1),
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;
    use crate::{
        model::{Auth, Collection, Request},
        storage::Store,
    };

    struct Place {
        dir: tempfile::TempDir,
    }

    impl Place {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let place = Self { dir };
            fs::create_dir(place.path("remote")).unwrap();
            place.git("remote", &["init", "--quiet", "--bare", "-b", "main"]);
            place
        }

        fn path(&self, name: &str) -> PathBuf {
            self.dir.path().join(name)
        }

        fn git(&self, name: &str, args: &[&str]) -> String {
            Git::new(&self.path(name), false).run(args).unwrap().text()
        }

        /// A folder of one person that is connected to the remote.
        fn person(&self, name: &str) -> PathBuf {
            let folder = self.path(name);
            let remote = self.path("remote").display().to_string();
            start(&folder, Some(&remote)).unwrap();
            set_identity(&folder, name, "test@example.com").unwrap();
            folder
        }

        fn remote_files(&self) -> Vec<String> {
            let text = self.git("remote", &["ls-tree", "-r", "--name-only", "main"]);
            text.lines().map(str::to_owned).collect()
        }
    }

    fn add_request(folder: &Path, name: &str, token: &str) {
        let mut store = Store::load(&folder.join("api")).unwrap();
        let mut request = Request {
            name: name.into(),
            ..Request::default()
        };
        if !token.is_empty() {
            request.auth = Auth::Bearer {
                token: token.into(),
            };
        }
        store.create_request(Path::new(""), &request).unwrap();
    }

    fn repository(folder: &Path) -> Repository {
        ready(folder).unwrap()
    }

    fn push_all(folder: &Path) {
        let review = review(folder).unwrap();
        assert_eq!(review.findings, []);
        push(folder, &review.message, &[]).unwrap();
    }

    #[test]
    fn two_people_share_a_collection() {
        let place = Place::new();
        let ann = place.person("ann");
        Store::create(&ann, &Collection::new("Api")).unwrap();
        add_request(&ann, "Login", "{{token}}");
        let status = repository(&ann);
        assert_eq!((status.ahead, status.behind), (0, 0));
        assert!(status.has_something_to_push());
        assert_eq!(review(&ann).unwrap().message, "Update 2 files in Api");
        push_all(&ann);
        let status = repository(&ann);
        assert!(!status.has_something_to_push() && status.remote_head == status.head);
        let upstream = place.git("ann", &["rev-parse", "--abbrev-ref", "main@{upstream}"]);
        assert_eq!(upstream, "origin/main");

        let bob = place.person("bob");
        assert_eq!(repository(&bob).behind, 1);
        pull(&bob).unwrap();
        assert_eq!(Store::load(&bob.join("api")).unwrap().nodes().len(), 1);
        fs::remove_file(bob.join("api/requests/login.json")).unwrap();
        push_all(&bob);

        assert_eq!(repository(&ann).behind, 0);
        fetch(&ann, true).unwrap();
        assert_eq!(repository(&ann).behind, 1);
        assert!(ann.join("api/requests/login.json").exists());
        assert_eq!(push(&ann, "x", &[]), Err(Error::Rejected));
        pull(&ann).unwrap();
        assert!(!ann.join("api/requests/login.json").exists());
    }

    #[test]
    fn only_files_of_collections_are_pushed() {
        let place = Place::new();
        let ann = place.person("ann");
        Store::create(&ann, &Collection::new("Api")).unwrap();
        let own = Store::create(&ann, &Collection::new("Own")).unwrap();
        place.git("ann/own", &["init", "--quiet"]);
        place.git("ann/own", &["add", "."]);
        fs::write(ann.join(".gitignore"), "").unwrap();
        for file in [".env", "notes.md", "api/dump.askpad.json", "api/x.json"] {
            fs::write(ann.join(file), "token=hush").unwrap();
        }
        // Someone staged this in a terminal.
        place.git("ann", &["add", "notes.md", ".env"]);
        assert_eq!(repository(&ann).nested, ["own"]);
        push_all(&ann);
        assert_eq!(place.remote_files(), [".gitignore", "api/collection.json"]);
        let rules = place.git("remote", &["show", "main:.gitignore"]);
        assert!(rules.contains(".env"));
        let staged = place.git("ann", &["diff", "--cached", "--name-only"]);
        assert_eq!(staged, ".env\nnotes.md");
        assert!(own.root().join(".git").exists());
    }

    #[test]
    fn a_conflict_changes_nothing() {
        let place = Place::new();
        let ann = place.person("ann");
        Store::create(&ann, &Collection::new("Api")).unwrap();
        push_all(&ann);
        let bob = place.person("bob");
        pull(&bob).unwrap();
        add_request(&ann, "From Ann", "");
        push_all(&ann);

        add_request(&bob, "From Bob", "");
        fetch(&bob, false).unwrap();
        let file = "api/collection.json".to_owned();
        assert_eq!(repository(&bob).overlap, std::slice::from_ref(&file));
        let before = fs::read_to_string(bob.join(&file)).unwrap();
        assert_eq!(pull(&bob), Err(Error::Conflict(vec![file.clone()])));

        place.git("bob", &["add", "api"]);
        place.git("bob", &["commit", "--quiet", "-m", "x"]);
        let status = repository(&bob);
        assert_eq!((status.ahead, status.behind), (1, 1));
        assert_eq!(status.overlap, [""; 0]);
        assert_eq!(pull(&bob), Err(Error::Conflict(vec![file.clone()])));
        assert_eq!(fs::read_to_string(bob.join(&file)).unwrap(), before);
        assert_eq!(repository(&bob).head, status.head);
        assert_eq!(repository(&bob).changed, [""; 0]);

        // Solved in a terminal.
        let git = Git::new(&bob, false);
        assert!(
            !git.try_run(&["merge", "origin/main"], &[])
                .unwrap()
                .is_success
        );
        let status = super::status(&bob, false).unwrap();
        assert!(matches!(status, Status::Unavailable(_)));
        fs::write(bob.join(&file), before).unwrap();
        place.git("bob", &["commit", "--quiet", "-am", "Solved"]);
        push_all(&bob);
        pull(&ann).unwrap();
        assert_eq!(Store::load(&ann.join("api")).unwrap().nodes().len(), 2);
    }

    #[test]
    fn separate_changes_are_merged() {
        let place = Place::new();
        let ann = place.person("ann");
        Store::create(&ann, &Collection::new("Api")).unwrap();
        push_all(&ann);
        let bob = place.person("bob");
        pull(&bob).unwrap();
        Store::create(&ann, &Collection::new("Second")).unwrap();
        push_all(&ann);
        Store::create(&bob, &Collection::new("Third")).unwrap();
        place.git("bob", &["add", "third"]);
        place.git("bob", &["commit", "--quiet", "-m", "x"]);
        fs::write(bob.join("notes.md"), "kept").unwrap();
        pull(&bob).unwrap();
        assert!(bob.join("second").is_dir() && bob.join("notes.md").is_file());
        push_all(&bob);
        assert_eq!(place.remote_files().len(), 4);
    }

    #[test]
    fn a_merge_that_breaks_json_is_undone() {
        let place = Place::new();
        let ann = place.person("ann");
        Store::create(&ann, &Collection::new("Api")).unwrap();
        let file = "api/requests/list.json";
        fs::write(ann.join(file), "[\n \n  \n   \n]\n").unwrap();
        push_all(&ann);
        let bob = place.person("bob");
        pull(&bob).unwrap();
        // Each side is valid. Git joins both without a conflict, but without a comma.
        fs::write(ann.join(file), "[\n1\n  \n   \n]\n").unwrap();
        push_all(&ann);
        let own = "[\n \n  \n2\n]\n";
        fs::write(bob.join(file), own).unwrap();
        place.git("bob", &["commit", "--quiet", "-am", "x"]);
        let head = repository(&bob).head;
        assert_eq!(pull(&bob), Err(Error::Conflict(vec![file.into()])));
        assert_eq!(fs::read_to_string(bob.join(file)).unwrap(), own);
        assert_eq!(repository(&bob).head, head);
    }

    #[test]
    fn secrets_are_found_before_a_push() {
        let place = Place::new();
        let ann = place.person("ann");
        Store::create(&ann, &Collection::new("Api")).unwrap();
        add_request(&ann, "Login", "hush-hush-hush");
        let found = review(&ann).unwrap().findings;
        assert_eq!(found.len(), 1);
        assert_eq!((&*found[0].item, found[0].is_old), ("Login", false));
        assert_eq!(push(&ann, "x", &[]), Err(Error::NotReviewed));
        assert!(repository(&ann).remote_head.is_none());
        let message = "Use ghp_a1B2a1B2a1B2a1B2a1B2a1B2a1B2a1B2a1B2";
        assert!(matches!(push(&ann, message, &found), Err(Error::Other(_))));

        // Removed again, but still in the commit that was just made.
        fs::remove_file(ann.join("api/requests/login.json")).unwrap();
        let found = review(&ann).unwrap().findings;
        assert_eq!(found.len(), 1);
        assert!(found[0].is_old);
        assert_eq!(push(&ann, "y", &[]), Err(Error::NotReviewed));
        push(&ann, "y", &found).unwrap();

        // What the remote has already is not reported again.
        add_request(&ann, "Second", "another-token");
        let found = review(&ann).unwrap().findings;
        assert_eq!(found.len(), 1);
        push(&ann, "z", &found).unwrap();
        let file = ann.join("api/requests/second.json");
        let text = fs::read_to_string(&file).unwrap();
        fs::write(&file, text.replace("GET", "POST")).unwrap();
        push_all(&ann);
    }

    #[test]
    fn private_files_are_no_longer_shared() {
        let place = Place::new();
        let ann = place.person("ann");
        Store::create(&ann, &Collection::new("Api")).unwrap();
        fs::write(ann.join(".env"), "A=1").unwrap();
        place.git("ann", &["add", "--force", ".env"]);
        place.git("ann", &["commit", "--quiet", "-m", "x"]);
        assert_eq!(repository(&ann).private, [".env"]);
        let found = review(&ann).unwrap().findings;
        assert_eq!(found[0].path, ".env");
        stop_sharing_private(&ann).unwrap();
        assert_eq!(repository(&ann).private, [""; 0]);
        assert!(ann.join(".env").exists());
        assert_eq!(review(&ann).unwrap().findings[0].path, ".env");
    }

    #[test]
    fn unusual_folders_are_explained() {
        let place = Place::new();
        let folder = place.path("plain");
        assert_eq!(status(&folder, true), Ok(Status::NoRepository));
        assert!(start(&folder, Some("--upload-pack=x")).is_err());
        assert!(start(&folder, Some("https://me:pw@host/x")).is_err());
        assert!(start(&folder, Some("/no/such/remote")).is_err());
        assert_eq!(status(&folder, true), Ok(Status::NoRepository));
        start(&folder, None).unwrap();
        assert!(folder.join(".gitignore").is_file());
        assert!(start(&folder, None).is_err());
        assert_eq!(repository(&folder).remote, None);
        add_remote(&folder, &place.path("remote").display().to_string()).unwrap();
        assert_eq!(repository(&folder).remote.as_deref(), Some("origin"));

        fs::create_dir(folder.join("inside")).unwrap();
        let inside = status(&folder.join("inside"), true).unwrap();
        assert!(matches!(inside, Status::Unavailable(text) if text.contains("another")));
        set_identity(&folder, "a", "a@example.com").unwrap();
        place.git("plain", &["commit", "--quiet", "--allow-empty", "-m", "x"]);
        place.git("plain", &["checkout", "--quiet", "--detach"]);
        let detached = status(&folder, true).unwrap();
        assert!(matches!(detached, Status::Unavailable(_)));
    }
}
