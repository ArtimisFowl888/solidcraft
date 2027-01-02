//! Running `git` (the copy installed beside the app, or else the one on the PATH) for [`crate::team_sync`]: a shared folder of designs kept in a Git
//! repository. Nothing here touches the window, so each step can be tested on its own.
//!
//! Design files are binary, so two people's changes to one design are never merged. The shared
//! version keeps the file's name and this computer's version is kept beside it as a copy.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use crate::team_server::private_http;

/// Files the app writes beside a design that must never be shared: open-design lock files,
/// backups, the temporary files of a save, and the copies of earlier versions that
/// [`old_version`] makes to look at.
const NEVER_SHARED: [&str; 4] = [".~*.lock", "*.bak", ".*.tmp", "* (version [0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f]*)*"];

/// What a sync changed, as paths relative to the shared folder.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Outcome {
    /// Files that arrived or changed from the team's version.
    pub updated: Vec<String>,
    /// Copies holding this computer's version of a file someone else also changed.
    pub copies: Vec<String>,
    /// Whether this computer's changes were sent.
    pub shared: bool,
}

/// The Git to run: the copy the Windows installer puts in the app's `git` folder, so that a PC
/// needs nothing else, and otherwise the `git` on the PATH.
fn program() -> PathBuf {
    let bundled = std::env::current_exe().ok().and_then(|exe| Some(exe.parent()?.join("git").join("cmd").join("git.exe")));
    match bundled {
        Some(git) if cfg!(windows) && git.is_file() => git,
        _ => PathBuf::from("git"),
    }
}

fn command(dir: Option<&Path>, args: &[&str]) -> Command {
    let mut command = Command::new(program());
    if let Some(dir) = dir {
        command.arg("-C").arg(dir);
    }
    command
        .args(args)
        // No console to ask on: a credential helper with its own window still works.
        .env("GIT_TERMINAL_PROMPT", "0")
        // `ext::` and other remote helpers run programs; a typed address must not.
        .env("GIT_ALLOW_PROTOCOL", "https:http:ssh:file")
        .stdin(Stdio::null());
    if private_network(dir, args) {
        command.env(PLAIN_HTTP_SIGN_IN, "true");
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    command
}

/// Git Credential Manager keeps passwords off plain HTTP unless this says otherwise.
const PLAIN_HTTP_SIGN_IN: &str = "GCM_ALLOW_UNSAFE_REMOTES";

/// Whether this run talks plain HTTP to a private address (Tailscale, or this computer): one named
/// in `args`, or one of the folder's remotes.
fn private_network(dir: Option<&Path>, args: &[&str]) -> bool {
    let remotes = |dir: &Path| std::fs::read_to_string(dir.join(".git").join("config")).unwrap_or_default();
    args.iter().any(|a| private_http(a)) || dir.is_some_and(|d| remotes(d).lines().any(|l| l.trim().strip_prefix("url = ").is_some_and(private_http)))
}

/// Run git and return what it printed, or what it said went wrong.
fn git(dir: Option<&Path>, args: &[&str]) -> Result<String, String> {
    let out = command(dir, args).output().map_err(|e| match e.kind() {
        std::io::ErrorKind::NotFound => "Git was not found. Reinstall WindCAD, or install Git".to_owned(),
        _ => format!("could not run git: {e}"),
    })?;
    if out.status.success() {
        return Ok(String::from_utf8_lossy(&out.stdout).into_owned());
    }
    let said = String::from_utf8_lossy(&out.stderr);
    let said = if said.trim().is_empty() { String::from_utf8_lossy(&out.stdout) } else { said };
    Err(said.trim().to_owned())
}

/// The names in a `-z` listing.
fn names(listing: &str) -> Vec<String> {
    listing.split('\0').filter(|n| !n.is_empty()).map(str::to_owned).collect()
}

/// The shared folder holding `path` (a file or a folder), when it is in a Git repository.
pub fn root_of(path: &Path) -> Option<PathBuf> {
    let dir = if path.is_dir() { path } else { path.parent()? };
    let root = git(Some(dir), &["rev-parse", "--show-toplevel"]).ok()?;
    let root = root.trim();
    (!root.is_empty()).then(|| PathBuf::from(root))
}

/// Copy the repository at `address` into a new folder inside `parent`, and return that folder.
pub fn connect(address: &str, parent: &Path) -> Result<PathBuf, String> {
    let address = address.trim();
    let name = address.trim_end_matches(['/', '\\']).rsplit(['/', '\\', ':']).next().unwrap_or_default();
    let name = name.strip_suffix(".git").unwrap_or(name);
    if name.is_empty() || name.starts_with('.') {
        return Err("that address does not end in a folder name".to_owned());
    }
    let into = parent.join(name);
    if into.exists() {
        return Err(format!("{} already exists", into.display()));
    }
    let into_text = into.to_str().ok_or("the folder's name is not valid text")?;
    // Keep files byte for byte: Git for Windows would otherwise rewrite line endings.
    git(Some(parent), &["clone", "-c", "core.autocrlf=false", "--", address, into_text])?;
    keep_out(&into)?;
    Ok(into)
}

/// Set the folder up, in the repository's own files, which are not themselves shared: leave out
/// [`NEVER_SHARED`], and never let Git combine two versions of a file. Git would otherwise merge the
/// lines of a text design (STEP, DXF, OBJ, JSON) into one that neither person made.
fn keep_out(root: &Path) -> Result<(), String> {
    add_lines(root, "info/exclude", &NEVER_SHARED)?;
    add_lines(root, "info/attributes", &["* -merge"])
}

/// Add to the repository's `file` the `lines` it lacks.
fn add_lines(root: &Path, file: &str, lines: &[&str]) -> Result<(), String> {
    let path = git(Some(root), &["rev-parse", "--git-path", file])?;
    let path = root.join(path.trim());
    let mut text = std::fs::read_to_string(&path).unwrap_or_default();
    let missing: Vec<&str> = lines.iter().copied().filter(|p| !text.lines().any(|l| l == *p)).collect();
    if missing.is_empty() {
        return Ok(());
    }
    if !text.is_empty() && !text.ends_with('\n') {
        text.push('\n');
    }
    for pattern in missing {
        text.push_str(pattern);
        text.push('\n');
    }
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    std::fs::write(&path, text).map_err(|e| e.to_string())
}

/// This computer's user name, for commits where Git has none configured, and for copy names.
fn user() -> String {
    let name = std::env::var("USERNAME").or_else(|_| std::env::var("USER")).unwrap_or_default();
    let name: String = name.chars().filter(|c| c.is_alphanumeric() || matches!(c, ' ' | '-' | '_' | '.')).collect();
    if name.is_empty() { "WindCAD".to_owned() } else { name }
}

/// Git with a name to commit under.
fn committing(root: &Path, args: &[&str]) -> Result<String, String> {
    let has = |key| git(Some(root), &["config", key]).is_ok_and(|v| !v.trim().is_empty());
    let name = format!("user.name={}", user());
    let email = format!("user.email={}@localhost", user().replace(' ', "."));
    let mut all = Vec::new();
    if !has("user.name") {
        all.extend(["-c", name.as_str()]);
    }
    if !has("user.email") {
        all.extend(["-c", email.as_str()]);
    }
    all.extend_from_slice(args);
    git(Some(root), &all)
}

/// Bring the team's changes into the folder; with a `message`, also save this computer's changes
/// under it and send them.
pub fn sync(root: &Path, message: Option<&str>) -> Result<Outcome, String> {
    if git(Some(root), &["rev-parse", "-q", "--verify", "MERGE_HEAD"]).is_ok() {
        return Err("a merge was left unfinished in this folder; ask IT to finish or cancel it".to_owned());
    }
    let branch = git(Some(root), &["symbolic-ref", "--short", "HEAD"]).map_err(|_| "no branch is checked out".to_owned())?;
    let branch = branch.trim();
    let theirs = format!("refs/remotes/origin/{branch}");
    keep_out(root)?;
    let mut outcome = Outcome::default();
    if let Some(message) = message {
        git(Some(root), &["add", "-A"])?;
        if !git(Some(root), &["diff", "--cached", "--name-only"])?.trim().is_empty() {
            committing(root, &["commit", "-q", "-m", message])?;
        }
    }
    // Someone else may send between our fetch and our push, so try again a few times.
    let mut tries = 0;
    loop {
        tries += 1;
        git(Some(root), &["fetch", "-q", "origin"])?;
        if git(Some(root), &["rev-parse", "-q", "--verify", &theirs]).is_ok() {
            merge(root, &theirs, None, Keep::Incoming(&user()), &mut outcome)?;
        }
        // An empty shared repository with nothing here either has nothing to send.
        if message.is_none() || git(Some(root), &["rev-parse", "-q", "--verify", "HEAD"]).is_err() {
            return Ok(outcome);
        }
        match git(Some(root), &["push", "-q", "-u", "origin", branch]) {
            Ok(_) => {
                outcome.shared = true;
                return Ok(outcome);
            }
            Err(e) if tries >= 3 => return Err(e),
            Err(_) => {}
        }
    }
}

/// Which side of a merge keeps a file's name; the other side's version is saved as a copy.
#[derive(Clone, Copy)]
pub enum Keep<'a> {
    /// The version being brought in, with the copy of the one here named after `0`.
    Incoming(&'a str),
    /// The version here, with the copy of the incoming one named after `0`.
    Here(&'a str),
}

/// Merge `theirs` into the checked-out branch, keeping both versions of a file changed twice.
fn merge(root: &Path, theirs: &str, message: Option<&str>, keep: Keep<'_>, outcome: &mut Outcome) -> Result<(), String> {
    keep_out(root)?;
    let before = git(Some(root), &["rev-parse", "-q", "--verify", "HEAD"]).ok();
    let said: Vec<&str> = match message {
        Some(message) => vec!["merge", "-q", "-m", message, theirs],
        None => vec!["merge", "-q", "--no-edit", theirs],
    };
    let merged = committing(root, &said);
    if let Err(error) = merged {
        if git(Some(root), &["rev-parse", "-q", "--verify", "MERGE_HEAD"]).is_err() {
            return Err(error);
        }
        if let Err(e) = keep_both(root, keep, outcome).and_then(|()| committing(root, &["commit", "-q", "--no-edit"]).map(drop)) {
            let _ = git(Some(root), &["merge", "--abort"]);
            return Err(e);
        }
    }
    let changed = match &before {
        Some(before) => git(Some(root), &["diff", "--name-only", "-z", "--diff-filter=AMR", before.trim(), "HEAD"])?,
        None => git(Some(root), &["ls-files", "-z"])?,
    };
    for name in names(&changed) {
        if !outcome.updated.contains(&name) && !outcome.copies.contains(&name) {
            outcome.updated.push(name);
        }
    }
    Ok(())
}

/// Settle every conflict: one side's version keeps the name, the other is kept as a copy. A file
/// one side deleted and the other changed is kept.
fn keep_both(root: &Path, keep: Keep<'_>, outcome: &mut Outcome) -> Result<(), String> {
    let (kept, copied, who) = match keep {
        Keep::Incoming(who) => ("--theirs", "--ours", who),
        Keep::Here(who) => ("--ours", "--theirs", who),
    };
    for name in names(&git(Some(root), &["diff", "--name-only", "-z", "--diff-filter=U"])?) {
        // A file name must not be read as a pattern.
        let spec = format!(":(literal){name}");
        let stages = git(Some(root), &["ls-files", "-u", "-z", "--", &spec])?;
        let has = |stage: &str| names(&stages).iter().any(|l| l.split('\t').next().is_some_and(|m| m.ends_with(stage)));
        match (has(" 2"), has(" 3")) {
            (true, true) => {
                git(Some(root), &["checkout", copied, "--", &spec])?;
                let copy = copy_name(root, &name, who);
                std::fs::copy(root.join(&name), root.join(&copy)).map_err(|e| e.to_string())?;
                git(Some(root), &["checkout", kept, "--", &spec])?;
                git(Some(root), &["add", "--", &spec, &format!(":(literal){copy}")])?;
                outcome.copies.push(copy);
                outcome.updated.push(name);
            }
            (ours, theirs) => {
                if ours {
                    git(Some(root), &["add", "--", &spec])?;
                } else if theirs {
                    git(Some(root), &["checkout", "--theirs", "--", &spec])?;
                    git(Some(root), &["add", "--", &spec])?;
                } else {
                    git(Some(root), &["rm", "-q", "--cached", "--", &spec])?;
                }
            }
        }
    }
    Ok(())
}

/// The address the folder was copied from.
pub fn remote(root: &Path, name: &str) -> Option<String> {
    let url = git(Some(root), &["remote", "get-url", name]).ok()?;
    let url = url.trim();
    (!url.is_empty()).then(|| url.to_owned())
}

/// The checked-out branch.
pub fn branch(root: &Path) -> Result<String, String> {
    let branch = git(Some(root), &["symbolic-ref", "--short", "HEAD"]).map_err(|_| "no branch is checked out".to_owned())?;
    Ok(branch.trim().to_owned())
}

/// Files changed on this computer and not yet sent, relative to the shared folder.
pub fn unsent(root: &Path) -> Result<Vec<String>, String> {
    let theirs = format!("refs/remotes/origin/{}", branch(root)?);
    let mut all = names(&git(Some(root), &["ls-files", "-z", "--others", "--exclude-standard"])?);
    if git(Some(root), &["rev-parse", "-q", "--verify", "HEAD"]).is_ok() {
        all.extend(names(&git(Some(root), &["diff", "--name-only", "-z", "HEAD"])?));
    }
    if git(Some(root), &["rev-parse", "-q", "--verify", &theirs]).is_ok() {
        all.extend(names(&git(Some(root), &["diff", "--name-only", "-z", &format!("{theirs}...HEAD")])?));
    }
    all.sort();
    all.dedup();
    Ok(all)
}

/// Write the version of `file` saved as `sha` to a new file beside it, and return that file.
pub fn old_version(root: &Path, sha: &str, file: &str) -> Result<PathBuf, String> {
    if sha.is_empty() || !sha.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err("that version has no name".to_owned());
    }
    git(Some(root), &["fetch", "-q", "origin"])?;
    keep_out(root)?;
    let out = command(Some(root), &["cat-file", "blob", &format!("{sha}:{file}")]).output().map_err(|e| e.to_string())?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).trim().to_owned());
    }
    let short = sha.get(..7).unwrap_or(sha);
    let copy = root.join(labelled_name(root, file, &format!("version {short}")));
    std::fs::write(&copy, out.stdout).map_err(|e| e.to_string())?;
    Ok(copy)
}

/// Note in a folder copied from a fork where the main project is, which is where check-outs live.
pub fn set_main(root: &Path, address: &str) -> Result<(), String> {
    let set = if remote(root, "upstream").is_some() { "set-url" } else { "add" };
    git(Some(root), &["remote", set, "upstream", "--", address]).map(drop)
}

/// For a folder copied from a fork: bring in the main project's changes and send them to the fork.
/// The main project's version of a file changed in both keeps the name.
pub fn from_main(root: &Path, address: &str) -> Result<Outcome, String> {
    set_main(root, address)?;
    git(Some(root), &["fetch", "-q", "upstream"])?;
    let branch = branch(root)?;
    let theirs = format!("refs/remotes/upstream/{branch}");
    let mut outcome = Outcome::default();
    if !unsent(root)?.is_empty() {
        // Bring the fork itself up to date first, so that unshared work is not merged over.
        return Err("share your changes first".to_owned());
    }
    if git(Some(root), &["rev-parse", "-q", "--verify", &theirs]).is_ok() {
        merge(root, &theirs, Some("Get the main project's changes"), Keep::Incoming(&user()), &mut outcome)?;
        git(Some(root), &["push", "-q", "-u", "origin", &branch])?;
    }
    Ok(outcome)
}

/// Run `work` on a temporary copy of the project at `address` with offer `number` fetched as
/// `FETCH_HEAD`, so that no one's folder is touched.
fn with_offer<T>(address: &str, number: u64, work: impl FnOnce(&Path) -> Result<T, String>) -> Result<T, String> {
    static COPIES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let copy = COPIES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let temp = std::env::temp_dir().join(format!("windcad-review-{}-{number}-{copy}", std::process::id()));
    let _ = std::fs::remove_dir_all(&temp);
    std::fs::create_dir_all(&temp).map_err(|e| e.to_string())?;
    let result = connect(address, &temp).and_then(|root| {
        git(Some(&root), &["fetch", "-q", "origin", &format!("refs/pull/{number}/head")])?;
        work(&root)
    });
    let _ = std::fs::remove_dir_all(&temp);
    result
}

/// The files that both the project and offer `number` changed, each in its own way. The server must
/// not merge those: it would combine the lines of a text file.
pub fn both_changed(address: &str, number: u64) -> Result<Vec<String>, String> {
    with_offer(address, number, |root| {
        let base = git(Some(root), &["merge-base", "HEAD", "FETCH_HEAD"])?;
        let since = |to: &str| git(Some(root), &["diff", "--name-only", "--no-renames", "-z", base.trim(), to]).map(|l| names(&l));
        let (here, theirs) = (since("HEAD")?, since("FETCH_HEAD")?);
        let differ = names(&git(Some(root), &["diff", "--name-only", "--no-renames", "-z", "HEAD", "FETCH_HEAD"])?);
        Ok(here.into_iter().filter(|f| theirs.contains(f) && differ.contains(f)).collect())
    })
}

/// Take a fork's offered changes (`number`) into the project at `address` when the server must not.
/// Returns what changed and the merge's name.
pub fn merge_offer(address: &str, number: u64, message: &str, keep: Keep<'_>) -> Result<(Outcome, String), String> {
    with_offer(address, number, |root| {
        let branch = branch(root)?;
        let mut outcome = Outcome::default();
        merge(root, "FETCH_HEAD", Some(message), keep, &mut outcome)?;
        git(Some(root), &["push", "-q", "origin", &branch])?;
        outcome.shared = true;
        let sha = git(Some(root), &["rev-parse", "HEAD"])?;
        Ok((outcome, sha.trim().to_owned()))
    })
}

/// Talk to the credential helper (on Windows, Git Credential Manager), so that the password lives
/// where Git itself looks for it and is never kept by this program.
fn credential(action: &str, address: &str, user: &str, secret: &str, ask: bool) -> Result<String, String> {
    use std::io::Write;
    let (protocol, rest) = address.split_once("://").ok_or("that is not a web address")?;
    let (authority, path) = rest.split_once('/').unwrap_or((rest, ""));
    let mut input = format!("protocol={protocol}\nhost={}\n", authority.rsplit('@').next().unwrap_or(authority));
    if !path.is_empty() {
        input.push_str(&format!("path={path}\n"));
    }
    for (key, value) in [("username", user), ("password", secret)] {
        if value.contains(['\n', '\r', '\0']) {
            return Err("a user name or password cannot hold a line break".to_owned());
        }
        if !value.is_empty() {
            input.push_str(&format!("{key}={value}\n"));
        }
    }
    input.push('\n');
    let mut run = command(None, &["credential", action]);
    run.env_remove("GIT_ASKPASS").env_remove("SSH_ASKPASS");
    if !ask {
        run.env("GCM_INTERACTIVE", "never");
    }
    if private_http(address) {
        run.env(PLAIN_HTTP_SIGN_IN, "true");
    }
    let mut child = run.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().map_err(|e| e.to_string())?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin.write_all(input.as_bytes()).map_err(|e| e.to_string())?;
    }
    let out = child.wait_with_output().map_err(|e| e.to_string())?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).trim().to_owned());
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// The stored sign-in for `address`: user name and password or token. With `ask`, the helper may
/// show its own sign-in window.
pub fn stored_sign_in(address: &str, user: &str, ask: bool) -> Option<(String, String)> {
    let said = credential("fill", address, user, "", ask).ok()?;
    let value = |key: &str| said.lines().find_map(|l| l.strip_prefix(key)).map(str::to_owned);
    Some((value("username=")?, value("password=")?))
}

/// Keep a sign-in that worked, or (`keep` false) forget one the server refused.
pub fn remember_sign_in(address: &str, user: &str, secret: &str, keep: bool) {
    // Without a helper there is nothing to keep it in, and nothing to do about that here.
    let _ = credential(if keep { "approve" } else { "reject" }, address, user, secret, false);
}

/// A free name beside `name` for `who`'s copy: `parts/arm.sc` → `parts/arm (who's copy).sc`.
fn copy_name(root: &Path, name: &str, who: &str) -> String {
    labelled_name(root, name, &format!("{who}'s copy"))
}

/// A free name beside `name` with `label` in brackets.
fn labelled_name(root: &Path, name: &str, label: &str) -> String {
    let (folder, file) = name.rsplit_once('/').map_or(("", name), |(d, f)| (d, f));
    let (stem, ext) = match file.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() => (stem, format!(".{ext}")),
        _ => (file, String::new()),
    };
    let folder = if folder.is_empty() { String::new() } else { format!("{folder}/") };
    let mut copy = format!("{folder}{stem} ({label}){ext}");
    let mut number = 2_u32;
    while root.join(&copy).exists() {
        copy = format!("{folder}{stem} ({label} {number}){ext}");
        number = number.saturating_add(1);
    }
    copy
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A shared repository and two people's folders, under a temporary folder of their own.
    fn team(test: &str) -> (PathBuf, PathBuf, PathBuf) {
        let base = std::env::temp_dir().join(format!("solidcraft-team-{test}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let (ann, ben) = (base.join("ann"), base.join("ben"));
        std::fs::create_dir_all(&ann).unwrap();
        std::fs::create_dir_all(&ben).unwrap();
        git(Some(&base), &["init", "-q", "--bare", "-b", "main", "cad.git"]).unwrap();
        let address = base.join("cad.git").to_string_lossy().into_owned();
        let ann = connect(&address, &ann).unwrap();
        let ben = connect(&address, &ben).unwrap();
        (base, ann, ben)
    }

    #[test]
    fn changes_travel_and_lock_files_stay_home() {
        let (base, ann, ben) = team("travel");
        std::fs::write(ann.join("arm.sc"), b"one").unwrap();
        std::fs::write(ann.join(".~arm.sc.lock"), b"lock").unwrap();
        std::fs::write(ann.join("arm.sc.bak"), b"old").unwrap();
        assert!(sync(&ann, Some("add arm")).unwrap().shared);
        let got = sync(&ben, None).unwrap();
        assert_eq!(got.updated, ["arm.sc"]);
        assert!(!got.shared);
        assert!(!ben.join(".~arm.sc.lock").exists() && !ben.join("arm.sc.bak").exists());
        let _ = std::fs::remove_dir_all(base);
    }

    #[test]
    fn two_changes_to_one_design_keep_both() {
        let (base, ann, ben) = team("both");
        std::fs::write(ann.join("arm.sc"), b"one").unwrap();
        sync(&ann, Some("add arm")).unwrap();
        sync(&ben, None).unwrap();
        std::fs::write(ann.join("arm.sc"), b"ann's").unwrap();
        sync(&ann, Some("ann")).unwrap();
        std::fs::write(ben.join("arm.sc"), b"ben's").unwrap();
        let got = sync(&ben, Some("ben")).unwrap();
        assert!(got.shared);
        assert_eq!(got.copies.len(), 1);
        assert_eq!(std::fs::read(ben.join("arm.sc")).unwrap(), b"ann's");
        assert_eq!(std::fs::read(ben.join(&got.copies[0])).unwrap(), b"ben's");
        assert_eq!(sync(&ann, None).unwrap().updated, got.copies);
        let _ = std::fs::remove_dir_all(base);
    }

    #[test]
    fn text_designs_are_never_combined_line_by_line() {
        let (base, ann, ben) = team("text");
        std::fs::write(ann.join("arm.step"), b"one\ntwo\nthree\nfour\nfive\n").unwrap();
        sync(&ann, Some("add arm")).unwrap();
        sync(&ben, None).unwrap();
        std::fs::write(ann.join("arm.step"), b"ONE\ntwo\nthree\nfour\nfive\n").unwrap();
        sync(&ann, Some("ann")).unwrap();
        std::fs::write(ben.join("arm.step"), b"one\ntwo\nthree\nfour\nFIVE\n").unwrap();
        let got = sync(&ben, Some("ben")).unwrap();
        assert_eq!(got.copies.len(), 1);
        assert_eq!(std::fs::read(ben.join("arm.step")).unwrap(), b"ONE\ntwo\nthree\nfour\nfive\n");
        assert_eq!(std::fs::read(ben.join(&got.copies[0])).unwrap(), b"one\ntwo\nthree\nfour\nFIVE\n");
        let _ = std::fs::remove_dir_all(base);
    }

    #[test]
    fn getting_the_latest_never_writes_over_unshared_work() {
        let (base, ann, ben) = team("unshared");
        std::fs::write(ann.join("arm.sc"), b"one").unwrap();
        sync(&ann, Some("add arm")).unwrap();
        sync(&ben, None).unwrap();
        std::fs::write(ann.join("arm.sc"), b"two").unwrap();
        sync(&ann, Some("change arm")).unwrap();
        std::fs::write(ben.join("arm.sc"), b"mine").unwrap();
        assert!(sync(&ben, None).is_err());
        assert_eq!(std::fs::read(ben.join("arm.sc")).unwrap(), b"mine");
        let _ = std::fs::remove_dir_all(base);
    }

    #[test]
    fn sign_in_over_plain_http_only_on_a_private_network() {
        let allowed = |dir: Option<&Path>, args: &[&str]| command(dir, args).get_envs().any(|(k, _)| k == PLAIN_HTTP_SIGN_IN);
        assert!(allowed(None, &["clone", "--", "http://100.101.102.103:3000/a/b.git", "b"]));
        assert!(!allowed(None, &["clone", "--", "http://git.example.com/a/b.git", "b"]));
        let (base, ann, _) = team("private");
        assert!(!allowed(Some(&ann), &["fetch", "origin"]));
        git(Some(&ann), &["remote", "set-url", "origin", "http://100.101.102.103:3000/a/b.git"]).unwrap();
        assert!(allowed(Some(&ann), &["fetch", "origin"]));
        let _ = std::fs::remove_dir_all(base);
    }

    #[test]
    fn a_copy_name_keeps_the_folder_and_extension() {
        let root = Path::new("/nonexistent");
        assert_eq!(copy_name(root, "parts/arm.sc", "ann"), "parts/arm (ann's copy).sc");
        assert_eq!(copy_name(root, "README", "ann"), "README (ann's copy)");
    }
}
