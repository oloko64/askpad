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
}

impl<P> Default for Dialogs<P> {
    fn default() -> Self {
        Self { open: Vec::new() }
    }
}

impl<P> Dialogs<P> {
    pub fn pick_file(&mut self, ctx: &Context, purpose: P) {
        self.wait(ctx, purpose, AsyncFileDialog::new().pick_file());
    }

    pub fn pick_folder(&mut self, ctx: &Context, purpose: P) {
        self.wait(ctx, purpose, AsyncFileDialog::new().pick_folder());
    }

    pub fn save_file(&mut self, ctx: &Context, purpose: P, name: &str) {
        self.wait(
            ctx,
            purpose,
            AsyncFileDialog::new().set_file_name(name).save_file(),
        );
    }

    fn wait(
        &mut self,
        ctx: &Context,
        purpose: P,
        dialog: impl Future<Output = Option<FileHandle>> + Send + 'static,
    ) {
        let (sender, receiver) = channel();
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
