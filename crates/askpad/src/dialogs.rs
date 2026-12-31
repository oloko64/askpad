//! File dialogs that do not block the window.

use std::{
    path::PathBuf,
    sync::mpsc::{Receiver, TryRecvError, channel},
};

use eframe::egui::Context;
use rfd::{AsyncFileDialog, FileHandle};

/// Open dialogs. `P` says what the chosen path is for.
pub struct Dialogs<P> {
    open: Vec<(P, Receiver<Option<PathBuf>>)>,
    /// Tests cannot use the dialogs of the system.
    answer: Option<PathBuf>,
}

impl<P> Default for Dialogs<P> {
    fn default() -> Self {
        Self {
            open: Vec::new(),
            answer: None,
        }
    }
}

impl<P> Dialogs<P> {
    pub fn pick_file(&mut self, ctx: &Context, purpose: P) {
        self.wait(ctx, purpose, || AsyncFileDialog::new().pick_file());
    }

    pub fn pick_folder(&mut self, ctx: &Context, purpose: P) {
        self.wait(ctx, purpose, || AsyncFileDialog::new().pick_folder());
    }

    pub fn save_file(&mut self, ctx: &Context, purpose: P, name: &str) {
        self.wait(ctx, purpose, || {
            AsyncFileDialog::new().set_file_name(name).save_file()
        });
    }

    pub fn answer_next_with(&mut self, path: PathBuf) {
        self.answer = Some(path);
    }

    /// On macOS, a dialog opens as soon as it is created, so `open` is not called in tests.
    fn wait<F>(&mut self, ctx: &Context, purpose: P, open: impl FnOnce() -> F)
    where
        F: Future<Output = Option<FileHandle>> + Send + 'static,
    {
        let (sender, receiver) = channel();
        if let Some(path) = self.answer.take() {
            let _ = sender.send(Some(path));
            ctx.request_repaint();
            self.open.push((purpose, receiver));
            return;
        }
        let dialog = open();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let path = pollster::block_on(dialog).map(PathBuf::from);
            if sender.send(path).is_ok() {
                ctx.request_repaint();
            }
        });
        self.open.push((purpose, receiver));
    }

    /// Dialogs in which a path was chosen since the last call.
    pub fn poll(&mut self) -> Vec<(P, PathBuf)> {
        let mut chosen = Vec::new();
        for (purpose, receiver) in std::mem::take(&mut self.open) {
            match receiver.try_recv() {
                Ok(Some(path)) => chosen.push((purpose, path)),
                Ok(None) | Err(TryRecvError::Disconnected) => {}
                Err(TryRecvError::Empty) => self.open.push((purpose, receiver)),
            }
        }
        chosen
    }
}
