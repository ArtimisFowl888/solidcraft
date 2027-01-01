//! File › Team: share designs through a Git repository without using Git by hand. The folder of
//! the open design is used (or the last one connected); the work runs off the window's thread.

use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, TryRecvError, channel};

use crate::SolveApp;
use crate::team_git::{self, Outcome};
use crate::ui_kit;

/// What the Team menu is doing.
#[derive(Default)]
pub struct State {
    /// The dialog that is open.
    pub(crate) dialog: Option<Dialog>,
    running: Option<Running>,
    /// The folder last connected or synced, used when no open design is in one.
    folder: Option<PathBuf>,
    /// The window, which finished work wakes.
    window: Option<egui::Context>,
}

/// A dialog waiting for its answer.
pub(crate) enum Dialog {
    Share {
        folder: PathBuf,
        message: String,
    },
    Connect {
        address: String,
    },
    /// Someone else changed the same files: where this computer's versions went. A dialog, since
    /// reloading the design writes its own status message.
    Copies {
        files: String,
    },
}

enum Running {
    Sync { folder: PathBuf, done: Receiver<Result<Outcome, String>> },
    Connect(Receiver<Result<PathBuf, String>>),
}

/// The File menu row ids.
pub(crate) const SHARE: &str = "team.share";
pub(crate) const GET: &str = "team.get";
pub(crate) const CONNECT: &str = "team.connect";

/// The File › Team submenu.
pub(crate) fn menu(app: &SolveApp) -> ui_kit::Item {
    let free = app.team.running.is_none();
    let row = |id: &str, label: &str, icon: &str| ui_kit::Item::action(id, label, icon).on_if(free);
    ui_kit::Item::submenu(
        "file.menu.team",
        tr!(app, "team.menu"),
        "open",
        vec![
            row(SHARE, tr!(app, "team.share"), "export"),
            row(GET, tr!(app, "team.get"), "import"),
            ui_kit::Item::sep(),
            row(CONNECT, tr!(app, "team.connect"), "open"),
        ],
    )
}

/// Run a Team menu row. False when `id` is not one.
pub(crate) fn run(app: &mut SolveApp, id: &str) -> bool {
    if ![SHARE, GET, CONNECT].contains(&id) {
        return false;
    }
    if app.team.running.is_some() {
        return true;
    }
    if id == CONNECT {
        app.team.dialog = Some(Dialog::Connect { address: String::new() });
        return true;
    }
    let open = app.session.path.as_deref().and_then(|p| team_git::root_of(Path::new(p)));
    let Some(folder) = open.or_else(|| app.team.folder.clone()) else {
        app.set_status(tr!("team.no_folder").to_owned(), true);
        return true;
    };
    if unsaved_in(app, &folder) {
        app.set_status(tr!("team.save_first").to_owned(), true);
    } else if id == SHARE {
        app.team.dialog = Some(Dialog::Share { folder, message: String::new() });
    } else {
        start_sync(app, folder, None);
    }
    true
}

/// Whether a design of `folder` is open with changes that are not in its file yet.
fn unsaved_in(app: &SolveApp, folder: &Path) -> bool {
    let folder = folder.canonicalize().unwrap_or_else(|_| folder.to_path_buf());
    crate::documents::open_sessions(app).into_iter().any(|s| {
        s.is_dirty() && !s.unchanged_import() && s.path.as_deref().is_some_and(|p| Path::new(p).canonicalize().is_ok_and(|p| p.starts_with(&folder)))
    })
}

/// Run `work` on a thread of its own, waking the window when it is done.
fn spawn<T: Send + 'static>(ctx: &egui::Context, work: impl FnOnce() -> Result<T, String> + Send + 'static) -> Receiver<Result<T, String>> {
    let (send, done) = channel();
    let ctx = ctx.clone();
    let failed = send.clone();
    let started = std::thread::Builder::new().name("team-git".into()).spawn(move || {
        let _ = send.send(work());
        ctx.request_repaint();
    });
    if let Err(e) = started {
        let _ = failed.send(Err(e.to_string()));
    }
    done
}

fn start_sync(app: &mut SolveApp, folder: PathBuf, message: Option<String>) {
    let Some(ctx) = app.team.window.clone() else { return };
    app.set_status_sticky(tr!("team.working"));
    let at = folder.clone();
    let done = spawn(&ctx, move || team_git::sync(&at, message.as_deref()));
    app.team.running = Some(Running::Sync { folder, done });
}

/// Take up finished work.
pub(crate) fn tick(app: &mut SolveApp, ctx: &egui::Context) {
    if app.team.window.is_none() {
        app.team.window = Some(ctx.clone());
    }
    let Some(running) = app.team.running.take() else { return };
    let gone = || Err(tr!("team.stopped").to_owned());
    match running {
        Running::Sync { folder, done } => match done.try_recv() {
            Err(TryRecvError::Empty) => app.team.running = Some(Running::Sync { folder, done }),
            Ok(result) => synced(app, folder, result),
            Err(TryRecvError::Disconnected) => synced(app, folder, gone().map(|()| Outcome::default())),
        },
        Running::Connect(done) => {
            let result = match done.try_recv() {
                Err(TryRecvError::Empty) => {
                    app.team.running = Some(Running::Connect(done));
                    return;
                }
                Ok(result) => result,
                Err(TryRecvError::Disconnected) => Err(tr!("team.stopped").to_owned()),
            };
            let _language = solidcraft_ui_text::scope(&app.preferences.language);
            match result {
                Ok(folder) => {
                    app.set_localized_status(tr!("team.connected", folder = &folder.display().to_string()), false);
                    app.team.folder = Some(folder);
                }
                Err(e) => app.set_localized_status(tr!("team.failed", error = &e), true),
            }
        }
    }
}

fn synced(app: &mut SolveApp, folder: PathBuf, result: Result<Outcome, String>) {
    let _language = solidcraft_ui_text::scope(&app.preferences.language);
    let outcome = match result {
        Ok(outcome) => outcome,
        Err(e) => return app.set_localized_status(tr!("team.failed", error = &e), true),
    };
    app.team.folder = Some(folder.clone());
    // Show the new version of the design in the window, unless it has changed here meanwhile.
    let shown = app.session.path.as_deref().and_then(|p| Path::new(p).canonicalize().ok());
    let replaced = shown.is_some_and(|shown| outcome.updated.iter().any(|n| folder.join(n).canonicalize().is_ok_and(|p| p == shown)));
    if replaced && !app.session.is_dirty() {
        crate::documents::revert(app);
    }
    let count = outcome.updated.len().to_string();
    if !outcome.copies.is_empty() {
        app.team.dialog = Some(Dialog::Copies { files: outcome.copies.join("\n") });
        return;
    }
    let message = if outcome.shared { tr!("team.shared", count = &count) } else { tr!("team.got", count = &count) };
    app.set_localized_status(message, false);
}

/// The Share and Connect dialogs.
pub(crate) fn show(app: &mut SolveApp, ctx: &egui::Context) {
    let Some(mut dialog) = app.team.dialog.take() else { return };
    let _language = solidcraft_ui_text::scope(&app.preferences.language);
    let (title, ok, detail, valid) = match &dialog {
        Dialog::Share { folder, message } => {
            (tr!("team.share_title"), tr!("team.share_action"), folder.display().to_string(), !message.trim().is_empty())
        }
        Dialog::Connect { address } => {
            (tr!("team.connect_title"), tr!("team.choose_folder"), tr!("team.connect_detail").to_owned(), !address.trim().is_empty())
        }
        Dialog::Copies { files } => (tr!("team.copies_title"), tr!("team.ok"), tr!("team.copies", files = files), true),
    };
    let back = if matches!(dialog, Dialog::Copies { .. }) { "" } else { tr!("ui.cancel") };
    let (closed, action) = ui_kit::Confirm::new(egui::Id::unique("sc_team_dialog"), "help", title).actions(ok, back, None).show(ctx, valid, |ui| {
        ui_kit::text(ui, &detail, ui_kit::Text::Report("team_dialog", false));
        match &mut dialog {
            Dialog::Share { message, .. } => {
                ui_kit::text_field(ui, message, tr!("team.message_hint"));
            }
            Dialog::Connect { address } => {
                ui_kit::text_field(ui, address, tr!("team.address_hint"));
            }
            Dialog::Copies { .. } => {}
        }
    });
    let cancel = closed || action == ui_kit::Action::Cancel || ctx.input(|x| x.key_pressed(egui::Key::Escape));
    if cancel {
        app.esc_handled = true;
        return;
    }
    if action != ui_kit::Action::Ok || !valid {
        app.team.dialog = Some(dialog);
        return;
    }
    match dialog {
        Dialog::Copies { .. } => {}
        Dialog::Share { folder, message } => start_sync(app, folder, Some(message.trim().to_owned())),
        Dialog::Connect { address } => app.pick_folder("", move |app, parent| {
            let (Some(parent), Some(ctx)) = (parent, app.team.window.clone()) else { return };
            app.set_status_sticky(tr!("team.working"));
            app.team.running = Some(Running::Connect(spawn(&ctx, move || team_git::connect(&address, Path::new(&parent)))));
        }),
    }
}
