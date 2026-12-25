//! The window for the variables, headers and auth of a collection and for its
//! environments. Nothing changes until "Save" is pressed.

use std::{path::PathBuf, sync::Arc};

use askpad_core::{
    model::{Auth, Environment, KeyValue, Variable},
    state::{COLLECTION_SCOPE, State, Values, environment_scope},
    storage::{Error, Store},
    trash::Trash,
    typed::{hide_in_collection, names_inside_collection, names_of},
    variables::{Scopes, Source},
};
use eframe::egui::{
    self, Align, Button, Context, Id, Label, Layout, RichText, ScrollArea, TextEdit, Ui,
};

use crate::{
    certificate_panel::CertificatePanel,
    fields::{self, DOTS, Secrets, remove_button, reveal_button, table},
    request_panel::auth_editor,
    token_panel,
    workspace::{Entry, Workspace},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Page {
    Collection,
    Environment(usize),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Section {
    Variables,
    Headers,
    Auth,
    Certificates,
}

struct EnvironmentDraft {
    /// `None` until it is saved for the first time.
    file: Option<String>,
    name: String,
    variables: Vec<Variable>,
    captured: Values,
}

pub struct Settings {
    pub root: PathBuf,
    page: Page,
    section: Section,
    title: String,
    variables: Vec<Variable>,
    captured: Values,
    headers: Vec<KeyValue>,
    auth: Auth,
    environments: Vec<EnvironmentDraft>,
    pub certificates: CertificatePanel,
    removed: Vec<String>,
    is_locked: bool,
}

impl Settings {
    pub fn new(entry: &Entry, is_locked: bool) -> Option<Self> {
        let store = entry.store.as_ref().ok()?;
        let collection = store.collection();
        let (variables, captured) = entry.state.load(COLLECTION_SCOPE, &collection.variables);
        let environments = store.environments().iter().filter_map(|environment| {
            let file = &environment.file;
            let value = &environment.environment.as_ref().ok()?.value;
            let (variables, captured) =
                entry.state.load(&environment_scope(file), &value.variables);
            Some(EnvironmentDraft {
                file: Some(file.clone()),
                name: value.name.clone(),
                variables,
                captured,
            })
        });
        Some(Self {
            root: entry.root.clone(),
            page: Page::Collection,
            section: Section::Variables,
            title: collection.name.clone(),
            variables,
            captured,
            headers: collection.headers.clone(),
            auth: collection.auth.clone(),
            environments: environments.collect(),
            certificates: CertificatePanel::new(&entry.certificates, is_locked),
            removed: Vec::new(),
            is_locked,
        })
    }

    /// Opens the page of an environment, or of a new one if there is none.
    pub fn show_environment(mut self, file: Option<&str>) -> Self {
        let index = self
            .environments
            .iter()
            .position(|environment| environment.file.as_deref() == file);
        match index {
            Some(index) => self.page = Page::Environment(index),
            None if self.environments.is_empty() => self.add_environment(),
            None => self.page = Page::Environment(0),
        }
        self
    }

    fn add_environment(&mut self) {
        self.environments.push(EnvironmentDraft {
            file: None,
            name: "New environment".into(),
            variables: Vec::new(),
            captured: Values::new(),
        });
        self.page = Page::Environment(self.environments.len() - 1);
    }

    fn secrets(&self) -> Secrets {
        if self.is_locked {
            Secrets::Locked
        } else {
            Secrets::Editable
        }
    }

    /// The variables that the fields on the open page can use.
    fn scopes(&self) -> Scopes {
        let with_captured = |variables: &[Variable], captured: &Values| {
            let mut state = State::default();
            state.values.insert(String::new(), captured.clone());
            state.apply("", variables)
        };
        let mut scopes = Scopes::default();
        scopes.is_locked = self.is_locked;
        if let Page::Environment(index) = self.page
            && let Some(environment) = self.environments.get(index)
        {
            scopes.add(
                Source::Environment(environment.name.clone()),
                &with_captured(&environment.variables, &environment.captured),
            );
        }
        scopes.add(
            Source::Collection,
            &with_captured(&self.variables, &self.captured),
        );
        scopes
    }

    /// Moves secrets that were typed into a header or the auth into variables. Returns
    /// their names.
    pub fn hide_typed_secrets(&mut self, workspace: &Workspace) -> Vec<String> {
        let entry = workspace.entry(&self.root);
        let mut others = entry
            .and_then(|entry| Some((entry, entry.store.as_ref().ok()?)))
            .map(|(entry, store)| names_inside_collection(store, &entry.state))
            .unwrap_or_default();
        others.extend(self.captured.keys().cloned());
        for environment in &self.environments {
            others.extend(names_of(&environment.variables));
            others.extend(environment.captured.keys().cloned());
        }
        hide_in_collection(
            &mut self.variables,
            &mut self.headers,
            &mut self.auth,
            &others,
        )
    }

    /// Whether something goes to the trash.
    pub fn deletes(&self) -> bool {
        !self.removed.is_empty()
    }

    /// Writes everything. The state is changed only if all files were written.
    pub fn save(&self, store: &mut Store, state: &mut State, trash: &Trash) -> Result<(), Error> {
        let mut new_state = state.clone();
        let public = new_state.store(COLLECTION_SCOPE, &self.variables, &self.captured);
        store.update_collection(|collection| {
            collection.variables = public;
            collection.headers.clone_from(&self.headers);
            collection.auth = self.auth.clone();
        })?;
        for file in &self.removed {
            store.delete_environment(file, trash)?;
            new_state.values.remove(&environment_scope(file));
            if new_state.environment.as_ref() == Some(file) {
                new_state.environment = None;
            }
        }
        for draft in &self.environments {
            let name = match draft.name.trim() {
                "" => "Unnamed",
                name => name,
            };
            let file = match &draft.file {
                Some(file) => file.clone(),
                None => store.create_environment(&Environment::new(name))?,
            };
            let scope = environment_scope(&file);
            let public = new_state.store(&scope, &draft.variables, &draft.captured);
            store.update_environment(&file, |environment| {
                name.clone_into(&mut environment.name);
                environment.variables = public;
            })?;
            if draft.file.is_none() && new_state.environment.is_none() {
                new_state.environment = Some(file);
            }
        }
        *state = new_state;
        Ok(())
    }
}

/// Shows the window. Returns whether the user wants to save.
pub fn show(ctx: &Context, settings: &mut Option<Settings>) -> bool {
    let Some(current) = settings.as_mut() else {
        return false;
    };
    fields::set_scopes(ctx, Arc::new(current.scopes()));
    let mut save = false;
    let mut cancel = false;
    let screen = ctx.content_rect().size();
    let response = egui::Modal::new(Id::unique("settings")).show(ctx, |ui| {
        ui.set_width((screen.x - 80.0).min(780.0));
        ui.set_height((screen.y - 100.0).min(480.0));
        egui::Panel::bottom("settings-buttons")
            .frame(egui::Frame::new())
            .show_separator_line(false)
            .show(ui, |ui| {
                ui.add_space(8.0);
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let button = Button::new(RichText::new("Save").strong())
                        .fill(ui.visuals().selection.bg_fill);
                    save = ui.add(button).clicked();
                    cancel = ui.button("Cancel").clicked();
                });
            });
        egui::Panel::left("settings-pages")
            .frame(egui::Frame::new())
            .exact_size(180.0)
            .resizable(false)
            .show(ui, |ui| pages(ui, current));
        egui::CentralPanel::default()
            .frame(egui::Frame::new().inner_margin(egui::Margin {
                left: 14,
                ..egui::Margin::ZERO
            }))
            .show(ui, |ui| match current.page {
                Page::Collection => collection_page(ui, current),
                Page::Environment(index) => environment_page(ui, current, index),
            });
    });
    if save && current.certificates.is_unfinished() {
        current.page = Page::Collection;
        current.section = Section::Certificates;
        save = false;
    }
    // A click next to the window must not throw the changes away.
    let escaped = response.should_close() && !response.backdrop_response.clicked();
    if cancel || (!save && escaped) {
        *settings = None;
        return false;
    }
    save
}

fn pages(ui: &mut Ui, settings: &mut Settings) {
    ui.with_layout(Layout::top_down_justified(Align::Min), |ui| {
        ui.selectable_value(&mut settings.page, Page::Collection, &settings.title);
        ui.add_space(8.0);
        ui.add(Label::new(RichText::new("Environments").weak().small()));
        ScrollArea::vertical().show(ui, |ui| {
            for (index, environment) in settings.environments.iter().enumerate() {
                ui.push_id(index, |ui| {
                    ui.selectable_value(
                        &mut settings.page,
                        Page::Environment(index),
                        &environment.name,
                    );
                });
            }
            if ui.button("Add environment").clicked() {
                settings.add_environment();
            }
        });
    });
}

fn collection_page(ui: &mut Ui, settings: &mut Settings) {
    ui.horizontal(|ui| {
        for (section, label) in [
            (Section::Variables, "Variables"),
            (Section::Headers, "Headers"),
            (Section::Auth, "Auth"),
            (Section::Certificates, "Certificates"),
        ] {
            ui.selectable_value(&mut settings.section, section, label);
        }
    });
    ui.add_space(4.0);
    let scroll = ScrollArea::vertical().auto_shrink(false);
    scroll.show(ui, |ui| match settings.section {
        Section::Variables => {
            ui.weak("Used by every request, unless the environment or the request sets the name.");
            let secrets = settings.secrets();
            table(ui, "variables", &mut settings.variables, "Value", secrets);
            captured_table(ui, &mut settings.captured);
        }
        Section::Headers => {
            ui.weak("Sent with every request. A header of the request or its folder with the same name wins.");
            table(ui, "headers", &mut settings.headers, "Value", Secrets::None);
        }
        Section::Auth => {
            ui.weak("Used by every request and folder whose auth is \"Inherited\".");
            // "Inherited" makes no sense here.
            if settings.auth == Auth::Inherit {
                settings.auth = Auth::None;
            }
            auth_editor(ui, &mut settings.auth, None);
            token_panel::hint(ui, &settings.auth);
        }
        Section::Certificates => {
            // A new environment has no file yet, so it cannot be chosen before it is saved.
            let environments = settings.environments.iter();
            let environments = environments
                .filter_map(|own| Some((own.file.clone()?, own.name.clone())))
                .collect::<Vec<_>>();
            settings.certificates.show(ui, &environments);
        }
    });
}

fn environment_page(ui: &mut Ui, settings: &mut Settings, index: usize) {
    let (secrets, is_locked) = (settings.secrets(), settings.is_locked);
    let Some(environment) = settings.environments.get_mut(index) else {
        settings.page = Page::Collection;
        return;
    };
    let mut remove = false;
    ui.horizontal(|ui| {
        ui.add(
            TextEdit::singleline(&mut environment.name)
                .hint_text("Name")
                .desired_width(260.0)
                .margin(egui::Margin::symmetric(7, 5)),
        )
        .accessible_name("Environment name");
        remove = ui
            .add_enabled(!is_locked, Button::new("Delete environment"))
            .on_disabled_hover_text("Unlock your secrets first")
            .clicked();
    });
    let file = environment.file.as_deref().unwrap_or_default();
    match settings.certificates.count_for(file) {
        0 => {}
        1 => {
            ui.weak("A certificate is only for this environment, and is deleted with it.");
        }
        n => {
            ui.weak(format!(
                "{n} certificates are only for this environment, and are deleted with it."
            ));
        }
    }
    ui.add_space(4.0);
    ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
        table(
            ui,
            "environment",
            &mut environment.variables,
            "Value",
            secrets,
        );
        captured_table(ui, &mut environment.captured);
    });
    if remove {
        let removed = settings.environments.remove(index);
        if let Some(file) = removed.file {
            settings.certificates.remove_environment(&file);
            settings.removed.push(file);
        }
        settings.page = Page::Collection;
    }
}

/// Values that were taken from responses. They win over the values in the files.
fn captured_table(ui: &mut Ui, captured: &mut Values) {
    if captured.is_empty() {
        return;
    }
    ui.add_space(12.0);
    ui.strong("Taken from responses");
    ui.weak("These stay on this computer and win over the values above.");
    let mut removed = None;
    for (name, value) in captured.iter() {
        ui.horizontal(|ui| {
            if remove_button(ui, "Forget this value") {
                removed = Some(name.clone());
            }
            ui.monospace(name);
            let shown = reveal_button(ui, name, value);
            let value = if shown { value } else { DOTS };
            ui.add(Label::new(RichText::new(value).monospace().weak()).truncate());
        });
    }
    if let Some(name) = removed {
        captured.remove(&name);
    }
}
