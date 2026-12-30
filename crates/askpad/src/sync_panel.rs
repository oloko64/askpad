//! Runs Git in the background and shows below the collections what can be synced.

use std::{
    path::{Path, PathBuf},
    sync::mpsc::{Receiver, TryRecvError, channel},
    time::{Duration, Instant},
};

use askpad_core::sync::{
    git::Error,
    repository::{self, Repository, Review, Status},
};
use eframe::egui::{Align, Button, Context, Layout, Ui};

use crate::{
    sync_window::{ConnectWindow, Outcome, ReviewWindow, Window},
    theme,
};

/// The remote is asked at most this often when the window gets the focus.
const FETCH_INTERVAL: Duration = Duration::from_mins(5);
const MAX_LISTED_FILES: usize = 5;

#[derive(Debug, Clone)]
pub enum Job {
    /// Changes nothing in the folder.
    Check {
        fetch: bool,
        is_quiet: bool,
    },
    Start(Option<String>),
    AddRemote(String),
    Review,
    Push(Push),
    Pull,
    StopSharing,
}

#[derive(Debug, Clone)]
pub struct Push {
    pub message: String,
    /// What the user saw and wants to push anyway.
    pub review: Review,
    /// Name and email address, if Git knows none.
    pub identity: Option<(String, String)>,
}

impl Job {
    fn is_check(&self) -> bool {
        matches!(self, Self::Check { .. })
    }

    fn label(&self) -> &'static str {
        match self {
            Self::Check { .. } | Self::Review => "Checking…",
            Self::Start(_) | Self::AddRemote(_) => "Connecting…",
            Self::Push(_) => "Pushing…",
            Self::Pull => "Pulling…",
            Self::StopSharing => "Please wait…",
        }
    }

    fn run(&self, folder: &Path) -> Result<Option<Review>, Error> {
        match self {
            Self::Check { fetch, is_quiet } => {
                if *fetch
                    && let Status::Ready(found) = repository::status(folder, true)?
                    && found.remote.is_some()
                {
                    repository::fetch(folder, *is_quiet)?;
                }
            }
            Self::Start(address) => repository::start(folder, address.as_deref())?,
            Self::AddRemote(address) => repository::add_remote(folder, address)?,
            Self::Review => return repository::review(folder).map(Some),
            Self::Push(push) => {
                if let Some((name, email)) = &push.identity {
                    repository::set_identity(folder, name, email)?;
                }
                repository::push(folder, &push.message, &push.review.findings)?;
            }
            Self::Pull => repository::pull(folder)?,
            Self::StopSharing => repository::stop_sharing_private(folder)?,
        }
        Ok(None)
    }
}

struct Running {
    job: Job,
    receiver: Receiver<Finished>,
}

struct Finished {
    result: Result<Option<Review>, Error>,
    status: Result<Status, Error>,
}

/// A pull that failed. It would fail again until one of the sides changes.
struct Conflict {
    head: Option<String>,
    remote_head: Option<String>,
    files: Vec<String>,
}

pub enum Event {
    Pulled,
    Pushed,
    Failed(String),
}

pub struct SyncPanel {
    folder: PathBuf,
    status: Option<Result<Status, Error>>,
    running: Option<Running>,
    /// Chosen by the user while a check was running.
    next: Option<Job>,
    must_check: bool,
    must_fetch: bool,
    fetched: Option<Instant>,
    fetch_error: Option<Error>,
    conflict: Option<Conflict>,
    window: Option<Window>,
}

impl SyncPanel {
    pub fn new(folder: PathBuf) -> Self {
        Self {
            folder,
            status: None,
            running: None,
            next: None,
            must_check: true,
            must_fetch: true,
            fetched: None,
            fetch_error: None,
            conflict: None,
            window: None,
        }
    }

    pub fn folder(&self) -> &Path {
        &self.folder
    }

    /// Whether a push would share what changes in a collection.
    pub fn is_shared(&self, root: &Path) -> bool {
        let has_remote = matches!(
            &self.status,
            Some(Ok(Status::Ready(repository))) if repository.remote.is_some()
        );
        has_remote && root.starts_with(&self.folder)
    }

    pub fn has_window(&self) -> bool {
        self.window.is_some()
    }

    pub fn close_window(&mut self) {
        self.window = None;
    }

    /// Files may have changed.
    pub fn check(&mut self) {
        self.must_check = true;
    }

    /// Another program had the focus, and maybe other people pushed.
    pub fn focused(&mut self) {
        self.must_check = true;
        let is_old = |time: Instant| time.elapsed() >= FETCH_INTERVAL;
        self.must_fetch |= self.fetched.is_none_or(is_old);
    }

    pub fn review(&mut self) {
        self.next = Some(Job::Review);
    }

    fn repository(&self) -> Option<&Repository> {
        match &self.status {
            Some(Ok(Status::Ready(repository))) => Some(repository),
            _ => None,
        }
    }

    /// The job that the user waits for.
    fn current(&self) -> Option<&Job> {
        let running = self.running.as_ref().map(|running| &running.job);
        running
            .filter(|job| !job.is_check())
            .or(self.next.as_ref())
            .or(running.filter(|job| {
                matches!(
                    job,
                    Job::Check {
                        is_quiet: false,
                        ..
                    }
                )
            }))
    }

    /// Takes over what is finished and starts what is next.
    pub fn poll(&mut self, ctx: &Context) -> Option<Event> {
        let mut event = None;
        if let Some(running) = &self.running {
            let finished = match running.receiver.try_recv() {
                Ok(finished) => Some(finished),
                Err(TryRecvError::Empty) => return None,
                Err(TryRecvError::Disconnected) => None,
            };
            let job = self.running.take()?.job;
            event = finished.and_then(|finished| self.finish(job, finished));
        }
        let job = self.next.take().or_else(|| {
            self.must_check.then_some(Job::Check {
                fetch: self.must_fetch,
                is_quiet: true,
            })
        });
        if let Some(job) = job {
            self.start(ctx, job);
        }
        event
    }

    fn start(&mut self, ctx: &Context, job: Job) {
        // Every job ends with a check.
        self.must_check = false;
        if let Job::Check { fetch: true, .. } = job {
            self.must_fetch = false;
            self.fetched = Some(Instant::now());
        }
        let (sender, receiver) = channel();
        let (folder, ctx, own) = (self.folder.clone(), ctx.clone(), job.clone());
        std::thread::spawn(move || {
            let result = own.run(&folder);
            let status = repository::status(&folder, true);
            if sender.send(Finished { result, status }).is_ok() {
                ctx.request_repaint();
            }
        });
        self.running = Some(Running { job, receiver });
    }

    fn finish(&mut self, job: Job, finished: Finished) -> Option<Event> {
        self.status = Some(finished.status);
        let (head, remote_head) = self
            .repository()
            .map(|found| (found.head.clone(), found.remote_head.clone()))
            .unwrap_or_default();
        self.conflict = self
            .conflict
            .take()
            .filter(|old| old.head == head && old.remote_head == remote_head);
        let result = finished.result;
        if let Some(window) = &mut self.window
            && !job.is_check()
        {
            window.set_error(result.as_ref().err().map(ToString::to_string));
        }
        match (job, result) {
            (Job::Check { fetch, .. }, result) => {
                if fetch {
                    self.fetch_error = result.err();
                }
                None
            }
            (Job::Start(_) | Job::AddRemote(_), result) => {
                if result.is_ok() {
                    self.window = None;
                }
                None
            }
            (Job::Review, result) => {
                if let (Some(Window::Review(window)), Ok(Some(review))) = (&mut self.window, result)
                {
                    window.set_review(review);
                }
                None
            }
            (Job::StopSharing, _) => {
                self.review();
                None
            }
            (Job::Push(_), Ok(_)) => {
                self.window = None;
                Some(Event::Pushed)
            }
            (Job::Push(_), Err(error)) => {
                match error {
                    Error::Rejected => {
                        self.next = Some(Job::Check {
                            fetch: true,
                            is_quiet: false,
                        });
                    }
                    Error::NotReviewed => self.review(),
                    _ => {}
                }
                None
            }
            (Job::Pull, Ok(_)) => Some(Event::Pulled),
            (Job::Pull, Err(Error::Conflict(files))) => {
                self.conflict = Some(Conflict {
                    head,
                    remote_head,
                    files,
                });
                None
            }
            (Job::Pull, Err(error)) => Some(Event::Failed(error.to_string())),
        }
    }

    /// Returns whether the user wants to see the folder.
    pub fn bar(&mut self, ui: &mut Ui) -> bool {
        let Some(status) = &self.status else {
            return false;
        };
        let mut must_open = false;
        let mut job = None;
        match status {
            Err(Error::Missing) => {
                ui.weak("Git is not installed")
                    .on_hover_text("Install Git to share your collections");
            }
            Err(error) => {
                problem(ui, &error.to_string());
                must_open = buttons(ui, &mut job);
            }
            Ok(Status::Unavailable(reason)) => {
                problem(ui, reason);
                must_open = buttons(ui, &mut job);
            }
            Ok(Status::NoRepository) => {
                let button = ui.button("Start Git…");
                if button
                    .on_hover_text("Share your collections with others through Git")
                    .clicked()
                {
                    self.window = Some(Window::Connect(ConnectWindow::new(false)));
                }
            }
            Ok(Status::Ready(repository)) => {
                must_open = self.ready(ui, repository, &mut job);
                if repository.remote.is_none() && ui.button("Add remote…").clicked() {
                    self.window = Some(Window::Connect(ConnectWindow::new(true)));
                }
            }
        }
        if matches!(job, Some(Job::Review)) {
            self.window = Some(Window::Review(ReviewWindow::default()));
        }
        if job.is_some() {
            self.next = job;
            ui.ctx().request_repaint();
        }
        must_open
    }

    fn ready(&self, ui: &mut Ui, repository: &Repository, job: &mut Option<Job>) -> bool {
        let current = self.current();
        ui.horizontal(|ui| {
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if repository.remote.is_some() && current.is_none() {
                    let button = ui.small_button("Check");
                    if button
                        .on_hover_text("Ask the remote for new changes")
                        .accessible_name("Check for changes")
                        .clicked()
                    {
                        *job = Some(Job::Check {
                            fetch: true,
                            is_quiet: false,
                        });
                    }
                }
                ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                    let text = current.map_or(repository.branch.as_str(), |job| job.label());
                    ui.weak(text);
                });
            });
        });
        let Some(remote) = &repository.remote else {
            return false;
        };
        let conflict = if repository.overlap.is_empty() {
            self.conflict.as_ref().map(|conflict| &conflict.files)
        } else {
            Some(&repository.overlap)
        };
        let is_free = current.is_none() && conflict.is_none();
        let changes = repository.changed.len() + repository.ahead;
        let counted = |label: &str, count: usize| match count {
            0 => label.to_owned(),
            count => format!("{label} ({count})"),
        };
        ui.horizontal(|ui| {
            let button = Button::new(counted("Pull", repository.behind));
            let is_new = repository.behind > 0;
            if ui
                .add_enabled(is_free && is_new, button)
                .on_hover_text(format!("Get the new changes from {remote}"))
                .on_disabled_hover_text(if conflict.is_some() {
                    "Solve the conflict first"
                } else {
                    "There is nothing new"
                })
                .clicked()
            {
                *job = Some(Job::Pull);
            }
            let button = Button::new(counted("Push", changes));
            let can_push = is_free && !is_new && repository.has_something_to_push();
            if ui
                .add_enabled(can_push, button)
                .on_hover_text(format!(
                    "Changed files: {}\nCommits that are only here: {}\nYou can look at everything first",
                    repository.changed.len(),
                    repository.ahead
                ))
                .on_disabled_hover_text(if conflict.is_some() {
                    "Solve the conflict first"
                } else if is_new {
                    "Pull the new changes first"
                } else {
                    "Everything is pushed"
                })
                .clicked()
            {
                *job = Some(Job::Review);
            }
        });
        if let Some(error) = &self.fetch_error {
            ui.weak("The remote could not be checked")
                .on_hover_text(error.to_string());
        }
        let Some(files) = conflict else { return false };
        problem(ui, "Changed here and on the remote:");
        for file in files.iter().take(MAX_LISTED_FILES) {
            ui.weak(file);
        }
        if files.len() > MAX_LISTED_FILES {
            ui.weak(format!("and {} more", files.len() - MAX_LISTED_FILES));
        }
        ui.label("Solve this with a Git tool, then come back. Your files were not changed.");
        ui.button("Open folder").clicked()
    }

    /// Returns what only the app can do.
    pub fn show_window(
        &mut self,
        ctx: &Context,
        unsaved: usize,
        is_locked: bool,
    ) -> Option<Outcome> {
        let is_busy = self.current().is_some();
        let repository = match &self.status {
            Some(Ok(Status::Ready(repository))) => Some(&**repository),
            _ => None,
        };
        let outcome = match self.window.as_mut()? {
            Window::Connect(window) => window.show(ctx, is_busy),
            Window::Review(window) => window.show(ctx, repository?, unsaved, is_locked, is_busy),
        }?;
        match outcome {
            Outcome::Close => self.window = None,
            Outcome::Run(job) => {
                self.next = Some(job);
                ctx.request_repaint();
            }
            outcome => return Some(outcome),
        }
        None
    }
}

fn problem(ui: &mut Ui, text: &str) {
    ui.colored_label(theme::warning(ui.visuals().dark_mode), text);
}

fn buttons(ui: &mut Ui, job: &mut Option<Job>) -> bool {
    let row = ui.horizontal(|ui| {
        if ui.button("Check again").clicked() {
            *job = Some(Job::Check {
                fetch: false,
                is_quiet: false,
            });
        }
        ui.button("Open folder").clicked()
    });
    row.inner
}
