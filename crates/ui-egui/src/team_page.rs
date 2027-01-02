//! The Team page of the File view: sign in to the team's Git server, see its projects and forks,
//! check files out so that two people do not change one design at once, look back at versions, and
//! answer changes offered from forks. [`crate::team_server`] talks to the server and
//! [`crate::team_git`] runs Git; every job runs off the window's thread.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::sync::mpsc::{Receiver, TryRecvError};

use serde_json::{Value, json};

use crate::SolveApp;
use crate::agent_chat::backend::{HttpFn, HttpRequest};
use crate::team_server::{self as server, Lock, Repo, Review, Server, Version};
use crate::team_sync::{After, spawn};
use crate::{team_git, team_sync, ui_kit};

static HTTP: OnceLock<HttpFn> = OnceLock::new();

/// Give the Team page its way onto the network. Without one (the browser, tests) it is hidden.
pub fn set_http(http: HttpFn) {
    let _ = HTTP.set(http);
}

pub(crate) fn available() -> bool {
    HTTP.get().is_some()
}

fn transport() -> Result<server::Transport, String> {
    let http = HTTP.get().cloned().ok_or("this build cannot reach a server")?;
    Ok(std::sync::Arc::new(move |method, url, headers, body| http(&HttpRequest { method, url: url.to_owned(), headers, body, timeout_s: 30 })))
}

#[derive(Default)]
struct Detail {
    files: Vec<String>,
    locks: Vec<Lock>,
    versions: Vec<Version>,
    /// The file the versions are of; the whole project otherwise.
    versions_of: Option<String>,
    reviews: Vec<Review>,
    forks: Vec<Repo>,
    /// Whether the account may answer reviews: it can write to the main project.
    can_answer: bool,
    /// Whether the account may release other people's check-outs.
    admin: bool,
    /// The files that are in this computer's copy, looked up once rather than every frame.
    here: BTreeSet<String>,
}

#[derive(Default)]
pub(crate) struct State {
    address: String,
    user: String,
    password: String,
    server: Option<Server>,
    repos: Vec<Repo>,
    open: Option<Repo>,
    detail: Detail,
    tab: usize,
    job: Option<Receiver<Result<Done, String>>>,
    /// What the last job said, and whether it was a failure.
    message: Option<(String, bool)>,
    /// Where each project was copied to on this computer, by plain address.
    folders: BTreeMap<String, PathBuf>,
    loaded: bool,
    /// An offer the server could not take, waiting for a choice of which version keeps the name.
    conflict: Option<(Review, Vec<String>)>,
    /// Someone else's check-out that an admin asked to release.
    release: Option<Lock>,
    /// The open design last looked up for a check-out, and the answer still to come.
    watched: Option<String>,
    watch: Option<Receiver<Result<Option<String>, String>>>,
}

impl State {
    /// Take the page's message away.
    pub fn hush(&mut self) {
        self.message = None;
    }

    /// Show `message` on the page.
    pub fn say(&mut self, message: String, failed: bool) {
        self.message = Some((message, failed));
    }

    /// Whether the page is asking a question of its own.
    pub fn asking(&self) -> bool {
        self.release.is_some()
    }
}

enum Done {
    SignedIn(Server, Vec<Repo>),
    Listed(Vec<Repo>),
    Loaded(Box<(Repo, Detail)>),
    /// Something changed on the server: say so and read the project again.
    Changed(String),
    Cloned(String, PathBuf, String),
    Versions(Option<String>, Vec<Version>),
    OpenCopy(PathBuf),
    Conflict(Review, Vec<String>),
}

enum Intent {
    SignIn,
    SignOut,
    Refresh,
    Select(Repo),
    Back,
    Copy,
    Fork,
    Get,
    Share,
    Folder,
    FromMain,
    SendForReview,
    OpenFile(String),
    CheckOut(String),
    CheckIn(Lock),
    Release(Lock),
    Versions(Option<String>),
    OpenVersion(String),
    Accept(Review),
    Keep(Review, bool),
    CancelConflict,
    Decline(Review),
}

/// The project that check-outs and reviews live on: the one a fork was made from.
fn main_of(repo: &Repo) -> &Repo {
    repo.parent.as_deref().unwrap_or(repo)
}

fn key(repo: &Repo) -> String {
    server::plain_address(&repo.clone_url)
}

fn settings_file() -> Option<PathBuf> {
    solidcraft_engine::recovery::data_dir().map(|dir| dir.join("team.json"))
}

/// The server, user name and project folders of last time. No password is kept here.
fn load(state: &mut State) {
    state.loaded = true;
    let Some(saved) = settings_file().and_then(|f| std::fs::read(f).ok()).and_then(|b| serde_json::from_slice::<Value>(&b).ok()) else { return };
    let text = |k: &str| saved.get(k).and_then(Value::as_str).unwrap_or_default().to_owned();
    state.address = text("server");
    state.user = text("user");
    if let Some(folders) = saved.get("folders").and_then(Value::as_object) {
        state.folders = folders.iter().filter_map(|(k, v)| Some((k.clone(), PathBuf::from(v.as_str()?)))).collect();
    }
}

fn save(state: &State) -> Result<(), String> {
    let Some(file) = settings_file() else { return Ok(()) };
    let folders: serde_json::Map<String, Value> = state.folders.iter().filter_map(|(k, v)| Some((k.clone(), Value::from(v.to_str()?)))).collect();
    let text = json!({"server": state.address, "user": state.user, "folders": folders}).to_string();
    if let Some(dir) = file.parent() {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    std::fs::write(file, text).map_err(|e| e.to_string())
}

/// This computer's copy of `repo`, if it has one that still points at it.
fn folder_of(state: &State, repo: &Repo) -> Option<PathBuf> {
    let folder = state.folders.get(&key(repo))?;
    let origin = team_git::remote(folder, "origin")?;
    (server::plain_address(&origin) == key(repo)).then(|| folder.clone())
}

/// Read what the page shows about one project.
fn read_project(server: &Server, repo: &Repo) -> Result<(Repo, Detail), String> {
    // The listing leaves out parts of a fork's parent, so ask for each on its own.
    let mut repo = server.repo(repo)?;
    if let Some(parent) = repo.parent.take() {
        repo.parent = Some(Box::new(server.repo(&parent)?));
    }
    let main = main_of(&repo).clone();
    let detail = Detail {
        files: server.files(&repo)?,
        locks: server.locks(&main)?,
        versions: server.versions(&repo, None)?,
        versions_of: None,
        reviews: server.reviews(&main)?,
        forks: server.forks(&main)?,
        can_answer: main.can_push,
        admin: main.admin,
        here: BTreeSet::new(),
    };
    Ok((repo, detail))
}

/// The check-outs that other people hold in the project `folder` was copied from. `known` is the
/// signed-in server; otherwise a sign-in this computer already has is used, without asking.
fn others_locks(known: Option<Server>, folder: &Path) -> Result<Vec<Lock>, String> {
    let Some(origin) = team_git::remote(folder, "origin") else { return Ok(Vec::new()) };
    let address = team_git::remote(folder, "upstream").unwrap_or(origin);
    if !address.starts_with("http") {
        return Ok(Vec::new());
    }
    let plain = server::plain_address(&address);
    let server = match known.filter(|s| plain.starts_with(&format!("{}/", server::plain_address(&s.base)))) {
        Some(server) => server,
        None => {
            // The address ends in owner/project.
            let base = address.trim_end_matches('/').rsplitn(3, '/').nth(2).unwrap_or_default();
            let (Ok(base), Some((user, secret))) = (server::server_address(base), team_git::stored_sign_in(&address, "", false)) else {
                return Ok(Vec::new());
            };
            Server::new(base, user, secret, transport()?)
        }
    };
    let project = Repo { clone_url: address, ..Repo::default() };
    Ok(server.locks(&project)?.into_iter().filter(|l| !l.mine).collect())
}

/// Refuse to send changes to a file that someone else has checked out.
pub(crate) fn guard(known: Option<Server>, folder: &Path) -> Result<(), String> {
    if !available() {
        return Ok(());
    }
    let locks = others_locks(known, folder).map_err(|e| format!("could not check who has files checked out: {e}"))?;
    if locks.is_empty() {
        return Ok(());
    }
    let changed = team_git::unsent(folder)?;
    let held: Vec<String> = locks.iter().filter(|l| changed.contains(&l.path)).map(|l| format!("{} ({})", l.path, l.owner)).collect();
    if held.is_empty() {
        return Ok(());
    }
    Err(format!("these files are checked out by someone else, so your changes to them were not shared: {}", held.join(", ")))
}

pub(crate) fn signed_in(app: &SolveApp) -> Option<Server> {
    app.team.page.server.clone()
}

fn start(app: &mut SolveApp, work: impl FnOnce() -> Result<Done, String> + Send + 'static) {
    let Some(ctx) = app.team.window.clone() else { return };
    if app.team.page.job.is_none() {
        app.team.page.message = None;
        app.team.page.job = Some(spawn(&ctx, work));
    }
}

/// A job that needs the signed-in server.
fn ask(app: &mut SolveApp, work: impl FnOnce(Server) -> Result<Done, String> + Send + 'static) {
    if let Some(server) = signed_in(app) {
        start(app, move || work(server));
    }
}

/// Read the server again, after work that changed it or this computer's copy.
pub(crate) fn reload(app: &mut SolveApp) {
    match app.team.page.open.clone() {
        Some(repo) => ask(app, move |server| read_project(&server, &repo).map(|loaded| Done::Loaded(Box::new(loaded)))),
        None => ask(app, |server| server.repos().map(Done::Listed)),
    }
}

fn sign_in(app: &mut SolveApp) {
    let page = &mut app.team.page;
    let address = match server::server_address(&page.address) {
        Ok(address) => address,
        Err(e) => {
            page.message = Some((e, true));
            return;
        }
    };
    page.address.clone_from(&address);
    let user = page.user.trim().to_owned();
    let typed = std::mem::take(&mut page.password);
    start(app, move || {
        let (user, secret) = if typed.is_empty() {
            team_git::stored_sign_in(&address, &user, true).ok_or("enter your password or an access token")?
        } else {
            (user, typed)
        };
        let mut server = Server::new(address.clone(), user.clone(), secret.clone(), transport()?);
        match server.me() {
            Ok(login) => {
                team_git::remember_sign_in(&address, &user, &secret, true);
                server.user = login;
                let repos = server.repos()?;
                Ok(Done::SignedIn(server, repos))
            }
            Err(e) => {
                if e.contains("did not accept") {
                    team_git::remember_sign_in(&address, &user, &secret, false);
                }
                Err(e)
            }
        }
    });
}

fn copy_project(app: &mut SolveApp, repo: Repo) {
    app.pick_folder("", move |app, parent| {
        let Some(parent) = parent else { return };
        start(app, move || {
            let folder = team_git::connect(&repo.clone_url, Path::new(&parent))?;
            if let Some(main) = &repo.parent {
                team_git::set_main(&folder, &main.clone_url)?;
            }
            let said = tr!("team.connected", folder = &folder.display().to_string());
            Ok(Done::Cloned(key(&repo), folder, said))
        });
    });
}

/// Run what follows a successful share.
pub(crate) fn after(app: &mut SolveApp, after: After) {
    match after {
        After::Release { project, lock } => ask(app, move |server| {
            server.unlock(&project, &lock.id, false)?;
            Ok(Done::Changed(tr!("team_page.checked_in", file = &lock.path)))
        }),
        After::Review { project, branch, title } => ask(app, move |server| {
            let new = server.open_review(&project, &branch, &title)?;
            Ok(Done::Changed(if new { tr!("team_page.sent_review") } else { tr!("team_page.added_review") }.to_owned()))
        }),
    }
}

fn accept(app: &mut SolveApp, review: Review, keep_fork: Option<bool>) {
    let Some(repo) = app.team.page.open.clone() else { return };
    let project = main_of(&repo).clone();
    ask(app, move |server| {
        let held: Vec<String> = server
            .locks(&project)?
            .into_iter()
            .filter(|l| !l.mine && !l.owner.eq_ignore_ascii_case(&review.author) && review.files.contains(&l.path))
            .map(|l| format!("{} ({})", l.path, l.owner))
            .collect();
        if !held.is_empty() {
            return Err(format!("these files are checked out by someone else: {}", held.join(", ")));
        }
        let accepted = tr!("team_page.accepted", author = &review.author);
        match keep_fork {
            None => {
                let both = team_git::both_changed(&project.clone_url, review.number)?;
                if both.is_empty() && server.merge_review(&project, review.number)? {
                    return Ok(Done::Changed(accepted));
                }
                let both = if both.is_empty() { review.files.clone() } else { both };
                Ok(Done::Conflict(review, both))
            }
            Some(keep_fork) => {
                let keep = if keep_fork { team_git::Keep::Incoming("main project") } else { team_git::Keep::Here(review.author.as_str()) };
                let message = format!("Accept {}'s changes: {}", review.author, review.title);
                let (outcome, sha) = team_git::merge_offer(&project.clone_url, review.number, &message, keep)?;
                server.close_review(&project, review.number, Some(&sha))?;
                let copies = outcome.copies.join(", ");
                Ok(Done::Changed(if copies.is_empty() { accepted } else { tr!("team_page.accepted_copies", files = &copies) }))
            }
        }
    });
}

fn act(app: &mut SolveApp, intent: Intent) {
    let open = app.team.page.open.clone();
    let folder = open.as_ref().and_then(|repo| folder_of(&app.team.page, repo));
    match intent {
        Intent::SignIn => sign_in(app),
        Intent::SignOut => {
            let page = &mut app.team.page;
            (page.server, page.open, page.conflict, page.message) = (None, None, None, None);
            page.repos.clear();
        }
        Intent::Refresh => reload(app),
        Intent::Select(repo) => {
            app.team.page.tab = 0;
            ask(app, move |server| read_project(&server, &repo).map(|loaded| Done::Loaded(Box::new(loaded))));
        }
        Intent::Back => {
            let page = &mut app.team.page;
            (page.open, page.conflict, page.message) = (None, None, None);
            page.detail = Detail::default();
            reload(app);
        }
        Intent::Copy => {
            if let Some(repo) = open {
                copy_project(app, repo);
            }
        }
        Intent::Fork => {
            if let Some(repo) = open {
                ask(app, move |server| {
                    let fork = server.fork(&repo)?;
                    read_project(&server, &fork).map(|loaded| Done::Loaded(Box::new(loaded)))
                });
            }
        }
        Intent::Get | Intent::Share => {
            if let Some(folder) = folder {
                team_sync::get_or_share(app, folder, matches!(intent, Intent::Share), None);
            }
        }
        Intent::Folder => {
            if let (Some(folder), Some(show)) = (folder, app.services.show_in_folder.as_ref()) {
                show(&folder.display().to_string());
            }
        }
        Intent::FromMain => {
            if let (Some(folder), Some(repo)) = (folder, open) {
                if team_sync::unsaved_in(app, &folder) {
                    app.team.page.message = Some((tr!("team.save_first").to_owned(), true));
                    return;
                }
                let address = main_of(&repo).clone_url.clone();
                start(app, move || {
                    let outcome = team_git::from_main(&folder, &address)?;
                    Ok(Done::Changed(tr!("team.got", count = &outcome.updated.len().to_string())))
                });
            }
        }
        Intent::SendForReview => {
            if let (Some(folder), Some(repo)) = (folder, open) {
                match team_git::branch(&folder) {
                    Ok(branch) => {
                        let after = After::Review { project: main_of(&repo).clone(), branch, title: String::new() };
                        team_sync::get_or_share(app, folder, true, Some(Box::new(after)));
                    }
                    Err(e) => app.team.page.message = Some((e, true)),
                }
            }
        }
        Intent::OpenFile(file) => {
            if let Some(folder) = folder {
                app.home.open = false;
                app.open_chosen_file(&folder.join(file).display().to_string());
            }
        }
        Intent::CheckOut(file) => {
            if let Some(repo) = open {
                let project = main_of(&repo).clone();
                ask(app, move |server| {
                    // Start from the latest version where that is safe to fetch.
                    if let Some(folder) = &folder {
                        let _ = team_git::sync(folder, None);
                    }
                    server.lock(&project, &file)?;
                    Ok(Done::Changed(tr!("team_page.checked_out", file = &file)))
                });
            }
        }
        Intent::CheckIn(lock) => {
            let Some(repo) = open else { return };
            let project = main_of(&repo).clone();
            let changed = folder.as_deref().is_some_and(|f| team_git::unsent(f).is_ok_and(|c| c.contains(&lock.path)));
            match folder {
                Some(folder) if changed || team_sync::unsaved_in(app, &folder) => {
                    team_sync::get_or_share(app, folder, true, Some(Box::new(After::Release { project, lock })));
                }
                _ => after(app, After::Release { project, lock }),
            }
        }
        Intent::Release(lock) => app.team.page.release = Some(lock),
        Intent::Versions(file) => {
            if let Some(repo) = open {
                app.team.page.tab = 1;
                ask(app, move |server| server.versions(&repo, file.as_deref()).map(|v| Done::Versions(file, v)));
            }
        }
        Intent::OpenVersion(sha) => {
            if let (Some(folder), Some(file)) = (folder, app.team.page.detail.versions_of.clone()) {
                start(app, move || team_git::old_version(&folder, &sha, &file).map(Done::OpenCopy));
            }
        }
        Intent::Accept(review) => accept(app, review, None),
        Intent::Keep(review, fork) => {
            app.team.page.conflict = None;
            accept(app, review, Some(fork));
        }
        Intent::CancelConflict => app.team.page.conflict = None,
        Intent::Decline(review) => {
            if let Some(repo) = open {
                let project = main_of(&repo).clone();
                ask(app, move |server| {
                    server.close_review(&project, review.number, None)?;
                    Ok(Done::Changed(tr!("team_page.declined").to_owned()))
                });
            }
        }
    }
}

fn finished(app: &mut SolveApp, result: Result<Done, String>) {
    let _language = solidcraft_ui_text::scope(&app.preferences.language);
    let done = match result {
        Ok(done) => done,
        Err(e) => {
            app.team.page.message = Some((e, true));
            return;
        }
    };
    let page = &mut app.team.page;
    match done {
        Done::SignedIn(server, repos) => {
            page.user.clone_from(&server.user);
            (page.server, page.repos, page.open) = (Some(server), repos, None);
            // A design opened before signing in could not be looked up: do that now.
            page.watched = None;
            if let Err(e) = save(page) {
                page.message = Some((e, true));
            }
        }
        Done::Listed(repos) => page.repos = repos,
        Done::Loaded(loaded) => {
            let (repo, mut detail) = *loaded;
            // The open design may already be in a copy of this project.
            let open = app.session.path.as_deref().and_then(|p| team_git::root_of(Path::new(p)));
            if let Some(root) = open.filter(|root| team_git::remote(root, "origin").is_some_and(|o| server::plain_address(&o) == key(&repo))) {
                page.folders.entry(key(&repo)).or_insert(root);
            }
            if let Some(folder) = folder_of(page, &repo) {
                detail.here = detail.files.iter().filter(|f| folder.join(f).is_file()).cloned().collect();
            }
            (page.open, page.detail) = (Some(repo), detail);
        }
        Done::Changed(said) => {
            page.message = Some((said.clone(), false));
            reload(app);
            // The reload clears the message: put it back.
            app.team.page.message = Some((said, false));
        }
        Done::Cloned(key, folder, said) => {
            page.folders.insert(key, folder.clone());
            page.message = Some((said, false));
            if let Err(e) = save(page) {
                page.message = Some((e, true));
            }
            app.team.folder = Some(folder);
            reload(app);
        }
        Done::Versions(of, versions) => (page.detail.versions_of, page.detail.versions) = (of, versions),
        Done::OpenCopy(file) => {
            app.home.open = false;
            app.open_chosen_file(&file.display().to_string());
        }
        Done::Conflict(review, both) => page.conflict = Some((review, both)),
    }
}

/// Take up finished work, and warn when a design that someone else has checked out is opened.
pub(crate) fn tick(app: &mut SolveApp) {
    if let Some(job) = app.team.page.job.take() {
        match job.try_recv() {
            Err(TryRecvError::Empty) => app.team.page.job = Some(job),
            Ok(result) => finished(app, result),
            Err(TryRecvError::Disconnected) => finished(app, Err(tr!("team.stopped").to_owned())),
        }
    }
    if let Some(watch) = app.team.page.watch.take() {
        match watch.try_recv() {
            Err(TryRecvError::Empty) => app.team.page.watch = Some(watch),
            Ok(Ok(Some(warning))) => app.set_localized_status(warning, true),
            _ => {}
        }
    }
    if !available() || app.team.page.watch.is_some() || app.session.path == app.team.page.watched {
        return;
    }
    app.team.page.watched.clone_from(&app.session.path);
    let (Some(path), Some(ctx)) = (app.session.path.clone(), app.team.window.clone()) else { return };
    let known = signed_in(app);
    let language = app.preferences.language.clone();
    app.team.page.watch = Some(spawn(&ctx, move || {
        let path = PathBuf::from(path);
        let Some(root) = team_git::root_of(&path) else { return Ok(None) };
        let full = path.canonicalize().map_err(|e| e.to_string())?;
        let root_full = root.canonicalize().map_err(|e| e.to_string())?;
        let Ok(inside) = full.strip_prefix(&root_full) else { return Ok(None) };
        let inside: Vec<String> = inside.components().map(|c| c.as_os_str().to_string_lossy().into_owned()).collect();
        let inside = inside.join("/");
        let held = others_locks(known, &root)?.into_iter().find(|l| l.path == inside);
        let _language = solidcraft_ui_text::scope(&language);
        Ok(held.map(|l| tr!("team_page.held", file = &l.path, who = &l.owner)))
    }));
}

/// The question before releasing someone else's check-out.
pub(crate) fn show(app: &mut SolveApp, ctx: &egui::Context) {
    let Some(lock) = app.team.page.release.take() else { return };
    let _language = solidcraft_ui_text::scope(&app.preferences.language);
    let question = tr!("team_page.release_question", file = &lock.path, who = &lock.owner);
    let (closed, action) = ui_kit::Confirm::new(egui::Id::unique("sc_team_release"), "help", tr!("team_page.release"))
        .actions(tr!("team_page.release"), tr!("ui.cancel"), None)
        .show(ctx, true, |ui| {
            ui_kit::text(ui, &question, ui_kit::Text::Report("team_release", false));
        });
    if closed || action == ui_kit::Action::Cancel || ctx.input_mut(|x| x.consume_key(egui::Modifiers::NONE, egui::Key::Escape)) {
        app.esc_handled = true;
    } else if action != ui_kit::Action::Ok {
        app.team.page.release = Some(lock);
    } else if let Some(repo) = app.team.page.open.clone() {
        let project = main_of(&repo).clone();
        ask(app, move |server| {
            server.unlock(&project, &lock.id, true)?;
            Ok(Done::Changed(tr!("team_page.checked_in", file = &lock.path)))
        });
    }
}

/// Lend the page's state to the File view while it draws, which borrows the rest of the app.
pub(crate) fn take(app: &mut SolveApp) -> State {
    if !app.team.page.loaded {
        load(&mut app.team.page);
    }
    std::mem::take(&mut app.team.page)
}

/// What was clicked while the page drew.
#[derive(Default)]
pub(crate) struct Clicked(Option<Intent>);

/// Give the state back and do what was clicked.
pub(crate) fn give_back(app: &mut SolveApp, state: State, clicked: Clicked) {
    app.team.page = state;
    if let Some(intent) = clicked.0 {
        let _language = solidcraft_ui_text::scope(&app.preferences.language);
        act(app, intent);
    }
}

fn button(ui: &mut egui::Ui, label: &str, enabled: bool) -> bool {
    let response = ui_kit::button(ui, label, ui_kit::Button::Enabled(enabled));
    solidcraft_ui_registry::publish_target(&format!("team:{label}"), response.rect);
    response.clicked()
}

fn note(ui: &mut egui::Ui, words: &str) {
    ui_kit::text(ui, words, ui_kit::Text::Report("team_page", false));
}

fn heading(ui: &mut egui::Ui, words: &str) {
    ui.add_space(solidcraft_theme::Tokens::get().space_12);
    ui_kit::FileView::section_title(ui, words);
    ui.add_space(solidcraft_theme::Tokens::get().space_6);
}

fn cell(row: &mut ui_kit::TableRow<'_>, words: &str) {
    row.cell(|ui| {
        ui_kit::text(ui, words, ui_kit::Text::Inline);
    });
}

/// A table whose `columns` (heading and share of the width) are followed by one for `actions`,
/// wide enough for those buttons side by side.
fn table(
    ui: &mut egui::Ui,
    id: &str,
    columns: &[(&str, f32)],
    actions: &[&str],
    empty: &str,
    rows: impl FnOnce(&mut egui::Ui, &mut ui_kit::Table<'_>),
) {
    let t = solidcraft_theme::Tokens::get();
    let buttons: f32 = actions.iter().map(|label| ui_kit::ContentWidth::button(ui, label) + ui.spacing().item_spacing.x).sum();
    let mut columns: Vec<_> =
        columns.iter().map(|(label, share)| ui_kit::Column::new(label, *share).flex().min_content_width(t.form_card_width / 3.0)).collect();
    columns.push(ui_kit::Column::new("", 0.0).icon_only().min_content_width(buttons + t.space_8));
    ui_kit::table_custom(ui, id, &columns, empty, |ui, table| {
        table.headers(ui, |_, _| false);
        rows(ui, table);
    });
}

/// The whole page, below the File view's title.
pub(crate) fn body(ui: &mut egui::Ui, state: &mut State, clicked: &mut Clicked) {
    ui.spacing_mut().item_spacing.y = solidcraft_theme::Tokens::get().space_6;
    let idle = state.job.is_none();
    if !idle {
        note(ui, tr!("team_page.working"));
    }
    if let Some((words, failed)) = &state.message {
        let look = if *failed { ui_kit::Text::Error("team_message") } else { ui_kit::Text::SuccessReport("team_message") };
        ui_kit::text(ui, words, look);
    }
    let Some(server) = state.server.clone() else {
        sign_in_form(ui, state, idle, clicked);
        return;
    };
    ui.horizontal_wrapped(|ui| {
        note(ui, &tr!("team_page.signed_in", user = &server.user, server = &server.base));
        if button(ui, tr!("team_page.refresh"), idle) {
            clicked.0 = Some(Intent::Refresh);
        }
        if button(ui, tr!("team_page.sign_out"), idle) {
            clicked.0 = Some(Intent::SignOut);
        }
    });
    match state.open.clone() {
        None => projects(ui, state, idle, clicked),
        Some(repo) => project(ui, state, &repo, idle, clicked),
    }
}

fn sign_in_form(ui: &mut egui::Ui, state: &mut State, idle: bool, clicked: &mut Clicked) {
    heading(ui, tr!("team_page.sign_in"));
    let width = solidcraft_theme::Tokens::get().form_card_width * 1.6;
    ui.scope(|ui| {
        ui.set_max_width(width.min(ui.available_width()));
        let (enter, _) = ui_kit::text_field(ui, &mut state.address, tr!("team_page.address_hint"));
        let (also, _) = ui_kit::text_field(ui, &mut state.user, tr!("team_page.user_hint"));
        let password = ui_kit::password_field(ui, egui::Id::unique("sc_team_password"), &mut state.password, tr!("team_page.password_hint"));
        let typed = password.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
        note(ui, tr!("team_page.stored_note"));
        if button(ui, tr!("team_page.sign_in"), idle && !state.address.trim().is_empty()) || (idle && (enter || also || typed)) {
            clicked.0 = Some(Intent::SignIn);
        }
    });
}

fn projects(ui: &mut egui::Ui, state: &State, idle: bool, clicked: &mut Clicked) {
    heading(ui, tr!("team_page.projects"));
    let columns = [(tr!("team_page.project"), 3.0), (tr!("team_page.kind"), 2.0), (tr!("team_page.folder"), 3.0)];
    table(ui, "team_projects", &columns, &[tr!("team_page.view")], tr!("team_page.no_projects"), |ui, table| {
        for repo in &state.repos {
            let kind = match &repo.parent {
                Some(parent) => tr!("team_page.fork_of", project = &parent.full_name),
                None if repo.private => tr!("team_page.private").to_owned(),
                None => tr!("team_page.public").to_owned(),
            };
            let folder = state.folders.get(&key(repo)).map(|f| f.display().to_string()).unwrap_or_default();
            table.row(ui, &repo.full_name, false, |row| {
                cell(row, &repo.full_name);
                cell(row, &kind);
                cell(row, &folder);
                row.cell(|ui| {
                    if button(ui, tr!("team_page.view"), idle) {
                        clicked.0 = Some(Intent::Select(repo.clone()));
                    }
                });
            });
        }
    });
}

fn project(ui: &mut egui::Ui, state: &mut State, repo: &Repo, idle: bool, clicked: &mut Clicked) {
    let folder = state.folders.get(&key(repo)).filter(|f| f.is_dir()).cloned();
    ui.horizontal_wrapped(|ui| {
        if button(ui, tr!("team_page.all_projects"), idle) {
            clicked.0 = Some(Intent::Back);
        }
    });
    heading(ui, &repo.full_name);
    if let Some(parent) = &repo.parent {
        note(ui, &tr!("team_page.fork_of", project = &parent.full_name));
    }
    ui.horizontal_wrapped(|ui| {
        let mut offer = |ui: &mut egui::Ui, label: &str, intent: Intent| {
            if button(ui, label, idle) {
                clicked.0 = Some(intent);
            }
        };
        if folder.is_none() {
            offer(ui, tr!("team_page.copy"), Intent::Copy);
        } else {
            offer(ui, tr!("team.get"), Intent::Get);
            offer(ui, tr!("team.share"), Intent::Share);
            if repo.parent.is_some() {
                offer(ui, tr!("team_page.from_main"), Intent::FromMain);
                offer(ui, tr!("team_page.send_review"), Intent::SendForReview);
            }
            offer(ui, tr!("team_page.show_folder"), Intent::Folder);
        }
        let own = state.server.as_ref().is_some_and(|s| s.user.eq_ignore_ascii_case(&repo.owner));
        if repo.parent.is_none() && !own {
            offer(ui, tr!("team_page.fork"), Intent::Fork);
        }
    });
    if folder.is_none() {
        note(ui, tr!("team_page.copy_note"));
    }
    ui.add_space(solidcraft_theme::Tokens::get().space_6);
    let waiting = state.detail.reviews.len().to_string();
    let reviews_tab = tr!("team_page.tab_reviews", count = &waiting);
    let tabs = [tr!("team_page.tab_files"), tr!("team_page.tab_versions"), reviews_tab.as_str()];
    ui_kit::segmented(ui, &mut state.tab, &tabs, ui_kit::Segments::default());
    match state.tab {
        1 => versions(ui, state, folder.is_some(), idle, clicked),
        2 => reviews(ui, state, idle, clicked),
        _ => files(ui, state, idle, clicked),
    }
}

fn files(ui: &mut egui::Ui, state: &State, idle: bool, clicked: &mut Clicked) {
    let detail = &state.detail;
    // A file can be checked out before it is first shared to the main project.
    let mut names: Vec<&str> = detail.files.iter().map(String::as_str).collect();
    names.extend(detail.locks.iter().map(|l| l.path.as_str()).filter(|p| !detail.files.iter().any(|f| f == p)));
    let columns = [(tr!("team_page.file"), 3.0), (tr!("team_page.held_by"), 1.5), (tr!("team_page.since"), 1.5)];
    let check = [tr!("team_page.check_out"), tr!("team_page.check_in"), tr!("team_page.release")]
        .into_iter()
        .max_by(|a, b| ui_kit::ContentWidth::button(ui, a).total_cmp(&ui_kit::ContentWidth::button(ui, b)))
        .unwrap_or_default();
    let actions = [check, tr!("team_page.open"), tr!("team_page.tab_versions")];
    table(ui, "team_files", &columns, &actions, tr!("team_page.no_files"), |ui, table| {
        for name in names {
            let lock = detail.locks.iter().find(|l| l.path == name);
            let holder = match lock {
                Some(l) if l.mine => tr!("team_page.you").to_owned(),
                Some(l) => l.owner.clone(),
                None => String::new(),
            };
            let since = lock.map(|l| crate::recovery_ui::ago(l.since)).unwrap_or_default();
            table.row(ui, name, lock.is_some_and(|l| l.mine), |row| {
                cell(row, name);
                cell(row, &holder);
                cell(row, &since);
                row.cell(|ui| {
                    ui.horizontal(|ui| {
                        match lock {
                            None => {
                                if button(ui, tr!("team_page.check_out"), idle) {
                                    clicked.0 = Some(Intent::CheckOut(name.to_owned()));
                                }
                            }
                            Some(l) if l.mine => {
                                if button(ui, tr!("team_page.check_in"), idle) {
                                    clicked.0 = Some(Intent::CheckIn(l.clone()));
                                }
                            }
                            Some(l) if detail.admin => {
                                if button(ui, tr!("team_page.release"), idle) {
                                    clicked.0 = Some(Intent::Release(l.clone()));
                                }
                            }
                            Some(_) => {}
                        }
                        if detail.here.contains(name) && button(ui, tr!("team_page.open"), idle) {
                            clicked.0 = Some(Intent::OpenFile(name.to_owned()));
                        }
                        if button(ui, tr!("team_page.tab_versions"), idle) {
                            clicked.0 = Some(Intent::Versions(Some(name.to_owned())));
                        }
                    });
                });
            });
        }
    });
}

fn versions(ui: &mut egui::Ui, state: &State, copied: bool, idle: bool, clicked: &mut Clicked) {
    let detail = &state.detail;
    if let Some(file) = &detail.versions_of {
        ui.horizontal_wrapped(|ui| {
            note(ui, &tr!("team_page.versions_of", file = file));
            if button(ui, tr!("team_page.all_files"), idle) {
                clicked.0 = Some(Intent::Versions(None));
            }
        });
    } else {
        note(ui, tr!("team_page.versions_note"));
    }
    let open = copied && detail.versions_of.is_some();
    let columns = [(tr!("team_page.when"), 1.5), (tr!("team_page.who"), 1.5), (tr!("team_page.what"), 4.0)];
    table(ui, "team_versions", &columns, &[tr!("team_page.open_copy")], tr!("team_page.no_versions"), |ui, table| {
        for version in &detail.versions {
            let when = crate::recovery_ui::ago(version.since);
            table.row(ui, &version.sha, false, |row| {
                cell(row, &when);
                cell(row, &version.who);
                cell(row, &version.message);
                row.cell(|ui| {
                    if open && button(ui, tr!("team_page.open_copy"), idle) {
                        clicked.0 = Some(Intent::OpenVersion(version.sha.clone()));
                    }
                });
            });
        }
    });
}

fn reviews(ui: &mut egui::Ui, state: &State, idle: bool, clicked: &mut Clicked) {
    let detail = &state.detail;
    if let Some((review, both)) = &state.conflict {
        note(ui, &tr!("team_page.conflict", author = &review.author, files = &both.join(", ")));
        ui.horizontal_wrapped(|ui| {
            if button(ui, tr!("team_page.keep_main"), idle) {
                clicked.0 = Some(Intent::Keep(review.clone(), false));
            }
            if button(ui, tr!("team_page.keep_fork"), idle) {
                clicked.0 = Some(Intent::Keep(review.clone(), true));
            }
            if button(ui, tr!("ui.cancel"), idle) {
                clicked.0 = Some(Intent::CancelConflict);
            }
        });
    }
    heading(ui, tr!("team_page.waiting"));
    let columns = [(tr!("team_page.what"), 3.0), (tr!("team_page.who"), 1.0), (tr!("team_page.files"), 2.0)];
    table(ui, "team_reviews", &columns, &[tr!("team_page.accept"), tr!("team_page.decline")], tr!("team_page.no_reviews"), |ui, table| {
        for review in &detail.reviews {
            table.row(ui, &review.number.to_string(), false, |row| {
                cell(row, &review.title);
                cell(row, &review.author);
                cell(row, &review.files.join(", "));
                row.cell(|ui| {
                    if detail.can_answer {
                        ui.horizontal(|ui| {
                            if button(ui, tr!("team_page.accept"), idle) {
                                clicked.0 = Some(Intent::Accept(review.clone()));
                            }
                            if button(ui, tr!("team_page.decline"), idle) {
                                clicked.0 = Some(Intent::Decline(review.clone()));
                            }
                        });
                    }
                });
            });
        }
    });
    heading(ui, tr!("team_page.forks"));
    let columns = [(tr!("team_page.project"), 1.0)];
    table(ui, "team_forks", &columns, &[tr!("team_page.view")], tr!("team_page.no_forks"), |ui, table| {
        for fork in &detail.forks {
            table.row(ui, &fork.full_name, false, |row| {
                cell(row, &fork.full_name);
                row.cell(|ui| {
                    if button(ui, tr!("team_page.view"), idle) {
                        clicked.0 = Some(Intent::Select(fork.clone()));
                    }
                });
            });
        }
    });
}
