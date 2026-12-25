//! The client certificates in the settings of a collection. A key can be added and
//! removed, but nothing here can show it.

use std::{
    path::PathBuf,
    sync::mpsc::{Receiver, TryRecvError, channel},
};

use askpad_core::certificates::{Certificate, Files, Host, Identity, read};
use eframe::egui::{
    Align, Button, Checkbox, ComboBox, Context, Frame, Label, Layout, RichText, Ui,
};
use jiff::{Timestamp, tz::TimeZone};

use crate::{
    fields::{remove_button, text_field},
    password::{Password, field},
    theme,
};

/// Which path the user wants to choose in a dialog.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileKind {
    Certificate,
    Key,
}

pub struct CertificatePanel {
    rows: Vec<Certificate>,
    form: Option<Form>,
    /// Files whose content was added.
    added: Vec<String>,
    is_locked: bool,
    choose: Option<FileKind>,
}

#[derive(Default)]
struct Form {
    /// The row that gets another certificate.
    replaces: Option<usize>,
    host: String,
    environment: Option<String>,
    certificate: String,
    key: String,
    passphrase: Password,
    error: Option<String>,
    reading: Option<Receiver<Result<Identity, String>>>,
}

/// File name and name.
type Environments = [(String, String)];

impl CertificatePanel {
    pub fn new(rows: &[Certificate], is_locked: bool) -> Self {
        Self {
            rows: rows.to_vec(),
            form: None,
            added: Vec::new(),
            is_locked,
            choose: None,
        }
    }

    /// The rows, or nothing while they are not known.
    pub fn rows(&self) -> Option<&[Certificate]> {
        (!self.is_locked).then_some(&self.rows)
    }

    /// Whether a certificate would be lost by saving now. Says so.
    pub fn is_unfinished(&mut self) -> bool {
        if let Some(form) = &mut self.form {
            form.error = Some("Use this certificate or go back first".into());
        }
        self.form.is_some()
    }

    pub fn count_for(&self, environment: &str) -> usize {
        let is_own = |row: &&Certificate| row.environment.as_deref() == Some(environment);
        self.rows.iter().filter(is_own).count()
    }

    pub fn remove_environment(&mut self, environment: &str) {
        self.rows
            .retain(|row| row.environment.as_deref() != Some(environment));
    }

    pub fn take_choice(&mut self) -> Option<FileKind> {
        self.choose.take()
    }

    pub fn set_file(&mut self, kind: FileKind, path: &std::path::Path) {
        if let Some(form) = &mut self.form {
            let path = path.display().to_string();
            match kind {
                FileKind::Certificate => form.certificate = path,
                FileKind::Key => form.key = path,
            }
        }
    }

    pub fn show(&mut self, ui: &mut Ui, environments: &Environments) {
        if self.is_locked {
            ui.weak("Unlock your secrets to see and change the certificates.");
            return;
        }
        self.receive();
        if let Some(form) = &mut self.form {
            match form.show(ui, environments) {
                Some(FormAction::Choose(kind)) => self.choose = Some(kind),
                Some(FormAction::Add) => form.read(ui.ctx()),
                Some(FormAction::Cancel) => self.form = None,
                None => {}
            }
            return;
        }
        ui.weak(
            "Shown to servers that ask for one. They stay encrypted on this computer and \
             are never shared, exported or pushed.",
        );
        ui.add_space(6.0);
        self.list(ui, environments);
        if ui.button("Add certificate…").clicked() {
            self.form = Some(Form::default());
        }
        if !self.added.is_empty() {
            ui.add_space(10.0);
            let color = theme::warning(ui.visuals().dark_mode);
            let files = self.added.join(", ");
            let text = format!(
                "After you save, askpad has its own encrypted copy and does not need {files} \
                 any more. Then delete the files, or keep them in a safe place."
            );
            ui.add(Label::new(RichText::new(text).color(color)).wrap());
        }
    }

    fn list(&mut self, ui: &mut Ui, environments: &Environments) {
        let mut removed = None;
        for (index, row) in self.rows.iter_mut().enumerate() {
            let name = row.identity.name.clone();
            ui.push_id(index, |ui| {
                Frame::group(ui.style()).show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.add(Checkbox::without_text(&mut row.enabled))
                            .on_hover_text("Whether it is sent")
                            .accessible_name(format!("Use {name}"));
                        text_field(ui, &mut row.host, "Host", 250.0)
                            .accessible_name(format!("Host of {name}"));
                        environment_menu(ui, &mut row.environment, environments, &name);
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if remove_button(ui, &format!("Remove {name}")) {
                                removed = Some(index);
                            }
                            let replace = ui.button("Replace…");
                            if replace
                                .on_hover_text("Use another file, for example after a renewal")
                                .accessible_name(format!("Replace {name}"))
                                .clicked()
                            {
                                self.form = Some(Form {
                                    replaces: Some(index),
                                    host: row.host.clone(),
                                    environment: row.environment.clone(),
                                    ..Form::default()
                                });
                            }
                        });
                    });
                    ui.horizontal(|ui| {
                        let is_dark = ui.visuals().dark_mode;
                        if row.identity.is_expired() {
                            let text = format!("Expired on {}", date(row.identity.expires));
                            ui.colored_label(theme::warning(is_dark), text);
                        } else {
                            ui.weak(format!("Valid until {}", date(row.identity.expires)));
                        }
                        ui.add(Label::new(&name).truncate());
                    });
                    if let Some(problem) = host_problem(&row.host) {
                        ui.colored_label(theme::warning(ui.visuals().dark_mode), problem);
                    }
                });
            });
        }
        if let Some(index) = removed {
            self.rows.remove(index);
        }
    }

    /// Takes over a certificate that was read in the background.
    fn receive(&mut self) {
        let Some(form) = &mut self.form else { return };
        let Some(reading) = &form.reading else { return };
        let result = match reading.try_recv() {
            Ok(result) => result,
            Err(TryRecvError::Empty) => return,
            Err(TryRecvError::Disconnected) => Err("This did not work".into()),
        };
        form.reading = None;
        let identity = match result {
            Ok(identity) => identity,
            Err(error) => {
                form.error = Some(error);
                return;
            }
        };
        let Some(form) = self.form.take() else { return };
        for path in [&form.certificate, &form.key] {
            let name = PathBuf::from(path.trim());
            let name = name.file_name().map(|name| name.to_string_lossy());
            self.added.extend(name.map(|name| format!("\"{name}\"")));
        }
        let row = Certificate {
            host: form.host.trim().to_owned(),
            environment: form.environment,
            enabled: true,
            identity,
        };
        match form.replaces.and_then(|index| self.rows.get_mut(index)) {
            Some(old) => {
                *old = Certificate {
                    enabled: old.enabled,
                    ..row
                }
            }
            None => self.rows.push(row),
        }
    }
}

enum FormAction {
    Choose(FileKind),
    Add,
    Cancel,
}

impl Form {
    fn show(&mut self, ui: &mut Ui, environments: &Environments) -> Option<FormAction> {
        let mut action = None;
        ui.strong(match self.replaces {
            Some(_) => "Replace certificate",
            None => "Add certificate",
        });
        ui.add_space(4.0);
        if self.reading.is_some() {
            ui.disable();
        }
        ui.horizontal(|ui| {
            text_field(ui, &mut self.host, "Host, such as api.example.com", 300.0)
                .on_hover_text(
                    "A port and a star are possible: api.example.com:8443, *.example.com. \
                     Variables work too.",
                )
                .accessible_name("Host");
            environment_menu(
                ui,
                &mut self.environment,
                environments,
                "the new certificate",
            );
        });
        for (kind, hint, name) in [
            (
                FileKind::Certificate,
                "Certificate file: PEM, DER, PFX or P12",
                "Certificate file",
            ),
            (
                FileKind::Key,
                "Key file, if the key is not in the certificate file",
                "Key file",
            ),
        ] {
            let path = match kind {
                FileKind::Certificate => &mut self.certificate,
                FileKind::Key => &mut self.key,
            };
            ui.horizontal(|ui| {
                let width = ui.available_width() - 90.0;
                text_field(ui, path, hint, width).accessible_name(name);
                let choose = ui.button("Choose…");
                if choose.accessible_name(format!("Choose {name}")).clicked() {
                    action = Some(FormAction::Choose(kind));
                }
            });
        }
        field(
            ui,
            &mut self.passphrase,
            "Passphrase of the file, if it has one",
            false,
        );
        ui.weak("The passphrase is only used now and is not saved.");
        if let Some(problem) = host_problem(&self.host).filter(|_| !self.host.trim().is_empty()) {
            ui.colored_label(theme::warning(ui.visuals().dark_mode), problem);
        }
        if let Some(error) = &self.error {
            let color = theme::error(ui.visuals().dark_mode);
            ui.add(Label::new(RichText::new(error).color(color)).wrap());
        }
        ui.add_space(8.0);
        ui.horizontal(|ui| {
            let is_complete =
                host_problem(&self.host).is_none() && !self.certificate.trim().is_empty();
            let button = Button::new(RichText::new("Use this certificate").strong());
            if ui.add_enabled(is_complete, button).clicked() {
                action = Some(FormAction::Add);
            }
            if ui.button("Back").clicked() {
                action = Some(FormAction::Cancel);
            }
            if self.reading.is_some() {
                ui.spinner();
            }
        });
        action
    }

    /// Reading a key is slow on purpose.
    fn read(&mut self, ctx: &Context) {
        self.error = None;
        let key = self.key.trim();
        let files = Files {
            certificate: self.certificate.trim().into(),
            key: (!key.is_empty()).then(|| key.into()),
        };
        let passphrase = self.passphrase.clone();
        let (sender, receiver) = channel();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            if sender.send(read(&files, passphrase.as_str())).is_ok() {
                ctx.request_repaint();
            }
        });
        self.reading = Some(receiver);
    }
}

fn environment_menu(
    ui: &mut Ui,
    selected: &mut Option<String>,
    environments: &Environments,
    certificate: &str,
) {
    let name = match selected {
        None => "All environments",
        Some(file) => environments
            .iter()
            .find(|(own, _)| own == file)
            .map_or("Unknown environment", |(_, name)| name),
    };
    ComboBox::from_id_salt("environment")
        .width(150.0)
        .selected_text(name)
        .show_ui(ui, |ui| {
            ui.selectable_value(selected, None, "All environments");
            for (file, name) in environments {
                ui.selectable_value(selected, Some(file.clone()), name);
            }
        })
        .response
        .accessible_name(format!("Environment of {certificate}"));
}

fn host_problem(host: &str) -> Option<&'static str> {
    // What a variable contains is only known when a request is sent.
    let is_known = host.contains("{{") || Host::parse(host).is_some();
    (!is_known).then_some("Enter a host, such as api.example.com or *.example.com")
}

fn date(seconds: i64) -> String {
    let time = Timestamp::from_second(seconds).unwrap_or_default();
    let time = time.to_zoned(TimeZone::system());
    time.strftime("%Y-%m-%d").to_string()
}
