//! The team's Git server (Forgejo or Gitea), for [`crate::team_page`]: projects, forks, versions,
//! check-outs and reviews. Check-outs are the server's Git LFS file locks, which need no LFS client
//! and no files stored in LFS. The HTTP transport is passed in, so nothing here touches the window.
//!
//! Everything the server sends is treated as untrusted: missing fields become empty, and paths are
//! checked before they are used on disk.

use std::sync::Arc;

use serde_json::{Value, json};

/// Sends a request (method, address, headers, body) and returns the status and the body.
pub(crate) type Transport = Arc<dyn Fn(&'static str, &str, Vec<(String, String)>, Option<Vec<u8>>) -> Result<(u16, Vec<u8>), String> + Send + Sync>;

/// A signed-in server.
#[derive(Clone)]
pub(crate) struct Server {
    /// `https://host[:port][/folder]`, with no slash at the end.
    pub base: String,
    pub user: String,
    secret: String,
    send: Transport,
}

#[derive(Clone, Default, Debug, PartialEq)]
pub(crate) struct Repo {
    pub owner: String,
    pub name: String,
    pub full_name: String,
    pub clone_url: String,
    pub default_branch: String,
    pub private: bool,
    /// Whether this account may send changes straight to it.
    pub can_push: bool,
    pub admin: bool,
    /// The project this is a fork of.
    pub parent: Option<Box<Repo>>,
}

#[derive(Clone, Default, Debug, PartialEq)]
pub(crate) struct Lock {
    pub id: String,
    /// Relative to the project's folder, with `/` between folders.
    pub path: String,
    pub owner: String,
    /// Seconds since 1970.
    pub since: u64,
    /// Whether the signed-in account holds it.
    pub mine: bool,
}

#[derive(Clone, Default, Debug, PartialEq)]
pub(crate) struct Version {
    pub sha: String,
    pub who: String,
    pub since: u64,
    pub message: String,
}

/// Changes offered from a fork (a pull request).
#[derive(Clone, Default, Debug, PartialEq)]
pub(crate) struct Review {
    pub number: u64,
    pub title: String,
    pub author: String,
    pub files: Vec<String>,
}

/// Whether plain HTTP to `host` is private the whole way: this computer, or a Tailscale address,
/// which Tailscale encrypts.
fn private_host(host: &str) -> bool {
    if let Ok(v4) = host.parse::<std::net::Ipv4Addr>() {
        let [first, second, ..] = v4.octets();
        return v4.is_loopback() || (first == 100 && (64..128).contains(&second));
    }
    if let Ok(v6) = host.parse::<std::net::Ipv6Addr>() {
        return v6.is_loopback() || v6.segments().starts_with(&[0xfd7a, 0x115c, 0xa1e0]);
    }
    host == "localhost" || host.ends_with(".ts.net")
}

/// The host in `user@host:port`, without the rest.
fn host_of(authority: &str) -> &str {
    let host = authority.rsplit('@').next().unwrap_or_default();
    match host.strip_prefix('[') {
        Some(v6) => v6.split(']').next().unwrap_or_default(),
        None => host.split(':').next().unwrap_or_default(),
    }
}

/// Whether `url` is plain HTTP to a private address, where a password may still be sent.
pub(crate) fn private_http(url: &str) -> bool {
    let Some((scheme, rest)) = url.split_once("://") else { return false };
    let host = host_of(rest.split(['/', '?', '#']).next().unwrap_or_default());
    scheme.eq_ignore_ascii_case("http") && private_host(&host.to_ascii_lowercase())
}

/// Check the server's address as typed, and put it in the one form used afterwards. Passwords only
/// travel over HTTPS, except to this computer and over Tailscale.
pub(crate) fn server_address(typed: &str) -> Result<String, String> {
    let typed = typed.trim().trim_end_matches('/');
    if typed.is_empty() || typed.contains(char::is_whitespace) || typed.contains(['?', '#', '@', '\\']) {
        return Err("that is not a server address".to_owned());
    }
    let (scheme, rest) = typed.split_once("://").unwrap_or(("https", typed));
    let scheme = scheme.to_ascii_lowercase();
    let authority = rest.split('/').next().unwrap_or_default().to_ascii_lowercase();
    let host = host_of(&authority);
    if host.is_empty() || !(scheme == "https" || (scheme == "http" && private_host(host))) {
        return Err("the server address must start with https:// (http:// is accepted for a Tailscale address)".to_owned());
    }
    let path = rest.split_once('/').map_or_else(String::new, |(_, p)| format!("/{p}"));
    Ok(format!("{scheme}://{authority}{path}"))
}

/// An address without a user name, `.git` or a final slash, in lower case: for comparing.
pub(crate) fn plain_address(url: &str) -> String {
    let url = url.trim().trim_end_matches('/');
    let url = url.strip_suffix(".git").unwrap_or(url);
    match url.split_once("://") {
        Some((scheme, rest)) => {
            let (authority, path) = rest.split_once('/').unwrap_or((rest, ""));
            let host = authority.rsplit('@').next().unwrap_or(authority);
            format!("{scheme}://{host}/{path}").trim_end_matches('/').to_lowercase()
        }
        None => url.to_lowercase(),
    }
}

/// Whether `path`, as sent by the server, stays inside the folder it is joined to.
pub(crate) fn safe_path(path: &str) -> bool {
    !path.is_empty() && !path.contains(['\\', ':', '\0']) && path.split('/').all(|part| !matches!(part, "" | "." | ".." | ".git"))
}

fn base64(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let n = (0..3).fold(0_u32, |n, i| (n << 8) | u32::from(chunk.get(i).copied().unwrap_or(0)));
        for i in 0..4 {
            let shown = i <= chunk.len();
            let c = TABLE.get(((n >> (18 - 6 * i)) & 63) as usize).copied().unwrap_or(b'A');
            out.push(if shown { char::from(c) } else { '=' });
        }
    }
    out
}

/// One part of an address's path.
fn part(text: &str) -> String {
    text.bytes().map(|b| if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) { char::from(b).to_string() } else { format!("%{b:02X}") }).collect()
}

/// `2027-01-02T04:01:09Z`, or with an offset, as seconds since 1970.
pub(crate) fn seconds(stamp: &str) -> u64 {
    let number = |from: usize, len: usize| stamp.get(from..from + len).and_then(|s| s.parse::<i64>().ok());
    let (Some(year), Some(month), Some(day), Some(hour), Some(minute), Some(second)) =
        (number(0, 4), number(5, 2), number(8, 2), number(11, 2), number(14, 2), number(17, 2))
    else {
        return 0;
    };
    let tail = stamp.get(19..).unwrap_or_default().trim_start_matches(|c: char| c == '.' || c.is_ascii_digit());
    let offset = match (tail.get(..1), tail.get(1..3).and_then(|h| h.parse::<i64>().ok()), tail.get(4..6).and_then(|m| m.parse::<i64>().ok())) {
        (Some(sign @ ("+" | "-")), Some(h), Some(m)) => (if sign == "+" { 1 } else { -1 }) * (h * 3600 + m * 60),
        _ => 0,
    };
    let days = crate::ui_kit::calendar::days_from_civil(year, month, day);
    u64::try_from(days * 86_400 + hour * 3600 + minute * 60 + second - offset).unwrap_or(0)
}

fn text(value: &Value, key: &str) -> String {
    value.get(key).and_then(Value::as_str).unwrap_or_default().to_owned()
}

fn flag(value: &Value, key: &str) -> bool {
    value.get(key).and_then(Value::as_bool).unwrap_or(false)
}

fn list<'a>(value: &'a Value, key: &str) -> &'a [Value] {
    value.get(key).and_then(Value::as_array).map_or(&[], Vec::as_slice)
}

fn items(value: &Value) -> &[Value] {
    value.as_array().map_or(&[], Vec::as_slice)
}

fn repo(value: &Value) -> Repo {
    let none = Value::Null;
    let owner = value.get("owner").unwrap_or(&none);
    let permissions = value.get("permissions").unwrap_or(&none);
    Repo {
        owner: text(owner, "login"),
        name: text(value, "name"),
        full_name: text(value, "full_name"),
        clone_url: text(value, "clone_url"),
        default_branch: text(value, "default_branch"),
        private: flag(value, "private"),
        can_push: flag(permissions, "push"),
        admin: flag(permissions, "admin"),
        parent: value.get("parent").filter(|p| p.is_object()).map(|p| Box::new(repo(p))),
    }
}

fn lock(value: &Value, mine: bool) -> Lock {
    let owner = value.get("owner").map(|o| text(o, "name")).unwrap_or_default();
    Lock { id: text(value, "id"), path: text(value, "path"), owner, since: seconds(&text(value, "locked_at")), mine }
}

/// What the server said went wrong.
fn refusal(status: u16, body: &Value) -> String {
    let said = text(body, "message");
    match status {
        401 => "the server did not accept that user name and password or token".to_owned(),
        403 if said.is_empty() => "your account is not allowed to do that".to_owned(),
        _ if said.is_empty() => format!("the server answered {status}"),
        _ => said,
    }
}

impl Server {
    pub fn new(base: String, user: String, secret: String, send: Transport) -> Self {
        Self { base, user, secret, send }
    }

    fn send(&self, method: &'static str, url: &str, kind: &str, body: Option<&Value>) -> Result<(u16, Value), String> {
        // The password goes to the signed-in server only, whatever address a reply names.
        if !plain_address(url).starts_with(&format!("{}/", plain_address(&self.base))) {
            return Err(format!("{url} is not on the server you signed in to"));
        }
        let auth = base64(format!("{}:{}", self.user, self.secret).as_bytes());
        let mut headers = vec![("Authorization".to_owned(), format!("Basic {auth}")), ("Accept".to_owned(), kind.to_owned())];
        let body = match body {
            Some(value) => {
                headers.push(("Content-Type".to_owned(), kind.to_owned()));
                Some(serde_json::to_vec(value).map_err(|e| e.to_string())?)
            }
            None => None,
        };
        let (status, reply) = (self.send)(method, url, headers, body)?;
        Ok((status, serde_json::from_slice(&reply).unwrap_or(Value::Null)))
    }

    fn api(&self, method: &'static str, path: &str, body: Option<&Value>) -> Result<(u16, Value), String> {
        self.send(method, &format!("{}/api/v1{path}", self.base), "application/json", body)
    }

    fn get(&self, path: &str) -> Result<Value, String> {
        match self.api("GET", path, None)? {
            (200, body) => Ok(body),
            (status, body) => Err(refusal(status, &body)),
        }
    }

    fn at(repo: &Repo) -> String {
        format!("/repos/{}/{}", part(&repo.owner), part(&repo.name))
    }

    /// A project as the server describes it, reached at the address signed in to. A server set up
    /// under another name (or `localhost`) would otherwise point Git and check-outs somewhere else.
    fn here(&self, value: &Value) -> Repo {
        let mut found = repo(value);
        let mut next = Some(&mut found);
        while let Some(project) = next {
            project.clone_url = format!("{}/{}/{}.git", self.base, part(&project.owner), part(&project.name));
            next = project.parent.as_deref_mut();
        }
        found
    }

    /// The account's user name as the server writes it.
    pub fn me(&self) -> Result<String, String> {
        Ok(text(&self.get("/user")?, "login"))
    }

    /// Every project this account can see, newest work first.
    pub fn repos(&self) -> Result<Vec<Repo>, String> {
        let mut all = Vec::new();
        for page in 1..=10 {
            let body = self.get(&format!("/repos/search?limit=50&page={page}&sort=updated&order=desc"))?;
            let found = list(&body, "data");
            all.extend(found.iter().map(|r| self.here(r)));
            if found.len() < 50 {
                break;
            }
        }
        Ok(all)
    }

    pub fn repo(&self, of: &Repo) -> Result<Repo, String> {
        Ok(self.here(&self.get(&Self::at(of))?))
    }

    /// Forks of a project that this account can see.
    pub fn forks(&self, of: &Repo) -> Result<Vec<Repo>, String> {
        Ok(items(&self.get(&format!("{}/forks?limit=50", Self::at(of)))?).iter().map(|r| self.here(r)).collect())
    }

    /// Make this account's own copy of a project on the server.
    pub fn fork(&self, of: &Repo) -> Result<Repo, String> {
        match self.api("POST", &format!("{}/forks", Self::at(of)), Some(&json!({})))? {
            (200..=202, body) => Ok(self.here(&body)),
            (status, body) => Err(refusal(status, &body)),
        }
    }

    /// The files of a branch. Empty for a project with nothing in it yet.
    pub fn files(&self, of: &Repo) -> Result<Vec<String>, String> {
        let path = format!("{}/git/trees/{}?recursive=true&per_page=1000", Self::at(of), part(&of.default_branch));
        match self.api("GET", &path, None)? {
            (200, body) => Ok(list(&body, "tree")
                .iter()
                .filter(|entry| text(entry, "type") == "blob")
                .map(|entry| text(entry, "path"))
                .filter(|path| safe_path(path))
                .collect()),
            (400 | 404 | 409, _) => Ok(Vec::new()),
            (status, body) => Err(refusal(status, &body)),
        }
    }

    /// The latest versions, of the whole project or of one file.
    pub fn versions(&self, of: &Repo, file: Option<&str>) -> Result<Vec<Version>, String> {
        let file = file.map(|f| format!("&path={}", part(f))).unwrap_or_default();
        let path = format!("{}/commits?limit=50&stat=false&files=false&verification=false{file}", Self::at(of));
        match self.api("GET", &path, None)? {
            (200, body) => Ok(items(&body)
                .iter()
                .map(|entry| {
                    let none = Value::Null;
                    let commit = entry.get("commit").unwrap_or(&none);
                    let author = commit.get("author").unwrap_or(&none);
                    let message = text(commit, "message").lines().next().unwrap_or_default().to_owned();
                    Version { sha: text(entry, "sha"), who: text(author, "name"), since: seconds(&text(author, "date")), message }
                })
                .collect()),
            (404 | 409, _) => Ok(Vec::new()),
            (status, body) => Err(refusal(status, &body)),
        }
    }

    /// Changes from forks waiting for an answer.
    pub fn reviews(&self, of: &Repo) -> Result<Vec<Review>, String> {
        let body = match self.api("GET", &format!("{}/pulls?state=open&limit=30", Self::at(of)), None)? {
            (200, body) => body,
            (404, _) => return Ok(Vec::new()),
            (status, body) => return Err(refusal(status, &body)),
        };
        items(&body)
            .iter()
            .map(|entry| {
                let number = entry.get("number").and_then(Value::as_u64).unwrap_or(0);
                let author = entry.get("user").map(|u| text(u, "login")).unwrap_or_default();
                let files = self.get(&format!("{}/pulls/{number}/files?limit=100", Self::at(of)))?;
                let files = items(&files).iter().map(|f| text(f, "filename")).collect();
                Ok(Review { number, title: text(entry, "title"), author, files })
            })
            .collect()
    }

    /// Offer a branch of this account's fork to the project. False when an offer was already open,
    /// which then holds the new changes too.
    pub fn open_review(&self, of: &Repo, branch: &str, title: &str) -> Result<bool, String> {
        let head = format!("{}:{branch}", self.user);
        let wanted = json!({"title": title, "head": head, "base": of.default_branch});
        match self.api("POST", &format!("{}/pulls", Self::at(of)), Some(&wanted))? {
            (201, _) => Ok(true),
            (409, _) => Ok(false),
            (status, body) => Err(refusal(status, &body)),
        }
    }

    /// Have the server take an offer. False when it will not, because both sides changed a file.
    pub fn merge_review(&self, of: &Repo, number: u64) -> Result<bool, String> {
        match self.api("POST", &format!("{}/pulls/{number}/merge", Self::at(of)), Some(&json!({"Do": "merge"})))? {
            (200, _) => Ok(true),
            (405 | 409, _) => Ok(false),
            (status, body) => Err(refusal(status, &body)),
        }
    }

    /// Close an offer: declined, or already merged here and pushed as `merged`.
    pub fn close_review(&self, of: &Repo, number: u64, merged: Option<&str>) -> Result<(), String> {
        if let Some(sha) = merged {
            let done = json!({"Do": "manually-merged", "MergeCommitID": sha});
            if self.api("POST", &format!("{}/pulls/{number}/merge", Self::at(of)), Some(&done))?.0 == 200 {
                return Ok(());
            }
        }
        match self.api("PATCH", &format!("{}/pulls/{number}", Self::at(of)), Some(&json!({"state": "closed"})))? {
            (200 | 201, _) => Ok(()),
            (status, body) => {
                // The push of the merge may have closed it already.
                match self.get(&format!("{}/pulls/{number}", Self::at(of))) {
                    Ok(now) if text(&now, "state") == "closed" => Ok(()),
                    _ => Err(refusal(status, &body)),
                }
            }
        }
    }

    fn lfs(&self, of: &Repo, method: &'static str, tail: &str, body: Option<&Value>) -> Result<(u16, Value), String> {
        let address = of.clone_url.trim_end_matches('/');
        let address = address.strip_suffix(".git").unwrap_or(address);
        self.send(method, &format!("{address}.git/info/lfs/locks{tail}"), "application/vnd.git-lfs+json", body)
    }

    /// Who has which file checked out.
    pub fn locks(&self, of: &Repo) -> Result<Vec<Lock>, String> {
        // `verify` sorts them into this account's and other people's, but needs write access.
        let (status, body) = self.lfs(of, "POST", "/verify", Some(&json!({"limit": 100})))?;
        if status == 200 {
            let ours = list(&body, "ours").iter().map(|l| lock(l, true));
            return Ok(ours.chain(list(&body, "theirs").iter().map(|l| lock(l, false))).collect());
        }
        match self.lfs(of, "GET", "?limit=100", None)? {
            (200, body) => Ok(list(&body, "locks")
                .iter()
                .map(|l| {
                    let mut l = lock(l, false);
                    l.mine = l.owner.eq_ignore_ascii_case(&self.user);
                    l
                })
                .collect()),
            // A server without file locking.
            (404 | 501, _) => Ok(Vec::new()),
            (status, body) => Err(refusal(status, &body)),
        }
    }

    /// Check a file out.
    pub fn lock(&self, of: &Repo, path: &str) -> Result<(), String> {
        match self.lfs(of, "POST", "", Some(&json!({"path": path})))? {
            (200 | 201, _) => Ok(()),
            (409, body) => {
                let holder = body.get("lock").map(|l| lock(l, false)).unwrap_or_default();
                Err(format!("{path} is already checked out by {}", holder.owner))
            }
            (403, _) => Err("you need write access to the project to check files out".to_owned()),
            (status, body) => Err(refusal(status, &body)),
        }
    }

    /// Check a file back in. `force` releases someone else's, which the server allows to admins.
    pub fn unlock(&self, of: &Repo, id: &str, force: bool) -> Result<(), String> {
        match self.lfs(of, "POST", &format!("/{}/unlock", part(id)), Some(&json!({"force": force})))? {
            (200 | 201, _) => Ok(()),
            (status, body) => Err(refusal(status, &body)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn passwords_only_travel_over_https_or_to_this_computer() {
        assert_eq!(server_address(" git.example.com/ ").unwrap(), "https://git.example.com");
        assert_eq!(server_address("HTTPS://Git.Example.com/Code").unwrap(), "https://git.example.com/Code");
        assert_eq!(server_address("http://127.0.0.1:3000").unwrap(), "http://127.0.0.1:3000");
        // Tailscale encrypts what goes to its own addresses and names.
        for tailnet in ["http://100.101.102.103:3000", "http://[fd7a:115c:a1e0::1]:3000", "http://gitbox.tail1234.ts.net"] {
            assert_eq!(server_address(tailnet).unwrap(), tailnet);
        }
        assert!(private_http("http://ann@100.64.0.1/a/b.git"));
        for public in ["https://100.101.102.103", "http://100.128.0.1", "http://192.168.1.5", "http://100.101.102.103.evil.example"] {
            assert!(!private_http(public), "{public}");
        }
        for bad in ["", "http://git.example.com", "ssh://git.example.com", "https://me@evil.example", "https://a b"] {
            assert!(server_address(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn projects_are_reached_at_the_signed_in_address() {
        let send: Transport = Arc::new(|_, _, _, _| Ok((200, Vec::new())));
        let server = Server::new("http://100.64.0.1:3000".to_owned(), "ann".to_owned(), String::new(), send);
        let told = json!({"name": "cad", "owner": {"login": "team"}, "clone_url": "http://localhost:3000/team/cad.git",
            "parent": {"name": "cad", "owner": {"login": "main"}, "clone_url": "https://git.example.com/main/cad.git"}});
        let found = server.here(&told);
        assert_eq!(found.clone_url, "http://100.64.0.1:3000/team/cad.git");
        assert_eq!(found.parent.unwrap().clone_url, "http://100.64.0.1:3000/main/cad.git");
    }

    #[test]
    fn server_paths_cannot_leave_the_folder() {
        assert!(safe_path("parts/arm.sc"));
        for bad in ["", "/etc/passwd", "../arm.sc", "a/../../b", "C:/x", "a\\b", ".git/config"] {
            assert!(!safe_path(bad), "{bad}");
        }
    }

    #[test]
    fn addresses_compare_without_user_names_or_endings() {
        assert_eq!(plain_address("https://ann@Git.example.com/Team/CAD.git/"), "https://git.example.com/team/cad");
        assert_eq!(plain_address("https://git.example.com"), "https://git.example.com");
    }

    #[test]
    fn basic_auth_and_times_are_encoded_right() {
        assert_eq!(base64(b"ann:pw"), "YW5uOnB3");
        assert_eq!(base64(b"ann:p"), "YW5uOnA=");
        assert_eq!(seconds("1970-01-02T00:00:01Z"), 86_401);
        assert_eq!(seconds("1970-01-01T06:00:00-06:00"), 43_200);
        assert_eq!(seconds("soon"), 0);
    }
}
