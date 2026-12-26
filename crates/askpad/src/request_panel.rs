//! The editor for the parts of a request.

use askpad_core::{
    document::Syntax,
    import::curl,
    json,
    model::{
        ApiKeyPlacement, Auth, Body, Capture, CaptureSource, Message, OAuth2, Part, PartValue,
        Request,
    },
};
use eframe::egui::{
    self, Button, ComboBox, DragValue, PopupCloseBehavior, RichText, ScrollArea, TextStyle, Ui,
};

use jiff::Zoned;

use crate::{
    body_search::BodySearch,
    fields::{Code, Secrets, code_field, remove_button, secret_field, table, text_field},
    folded_body::FoldedBody,
    history_window,
    tab::{Context, Tab},
    theme, token_panel,
};

const METHODS: [&str; 7] = ["GET", "POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Section {
    Params,
    Headers,
    Auth,
    Body,
    Variables,
    Extract,
    Options,
}

/// What the user asked for. The app carries it out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    Send,
    Cancel,
    Save,
    ShowCode,
    /// Sends the message with this number over the connection.
    SendMessage(usize),
    /// A curl command was pasted as the URL.
    ImportCurl(String),
    ChooseBodyFile,
    ChoosePartFile(usize),
    Token(token_panel::Action),
}

/// Says that a tab has a copy from the history. Returns whether to open the original.
pub fn history_line(ui: &mut Ui, tab: &Tab, has_original: bool) -> bool {
    let Some(copy) = &tab.history else {
        return false;
    };
    let mut text = format!(
        "From the history, {}. Changes here do not affect the original request.",
        history_window::sent(copy.time, &Zoned::now())
    );
    let mut variables = tab.request.variables.iter();
    if variables.any(|variable| variable.secret && variable.value.is_empty()) {
        text.push_str(" The values of its secrets are not kept in the history.");
    }
    let mut open = false;
    ui.horizontal_wrapped(|ui| {
        ui.label(text);
        if has_original {
            open = ui
                .button("Open original")
                .on_hover_text("The request that this was sent from, as it is now")
                .clicked();
        }
    });
    ui.add_space(4.0);
    open
}

pub fn url_bar(ui: &mut Ui, tab: &mut Tab, context: &Context) -> Option<Action> {
    let mut action = None;
    let loading = tab.is_running();
    let is_websocket = tab.request.is_websocket();
    ui.horizontal(|ui| {
        method_menu(ui, tab);
        let button_width = 78.0;
        let code_width = 54.0;
        let (save_label, save_width) = match &tab.history {
            Some(_) if ui.available_width() >= 480.0 => ("Save as new…", 104.0),
            Some(_) => ("Save…", code_width),
            None => ("Save", code_width),
        };
        let gaps = ui.spacing().item_spacing.x * 3.0;
        let width = ui.available_width() - button_width - save_width - code_width - gaps;
        let field = text_field(ui, &mut tab.request.url, "URL or curl command", width)
            .accessible_name("URL");
        let pasted = ui.input(|input| {
            input.events.iter().find_map(|event| match event {
                egui::Event::Paste(text) => Some(text.clone()),
                _ => None,
            })
        });
        match pasted.filter(|_| field.changed()) {
            Some(text) if curl::is_curl(&text) => action = Some(Action::ImportCurl(text)),
            Some(_) => tab.move_query_to_params(),
            None if field.lost_focus() => tab.move_query_to_params(),
            None => {}
        }
        if field.changed() && !is_websocket && is_websocket_url(&tab.request.url) {
            set_websocket(tab, true);
        }
        if field.lost_focus() && ui.input(|input| input.key_pressed(egui::Key::Enter)) {
            action = Some(Action::Send);
        }
        let (label, hint) = match (is_websocket, loading) {
            (false, false) => ("Send", "Ctrl+Enter"),
            (false, true) => ("Cancel", "Stop this request"),
            (true, false) => ("Connect", "Ctrl+Enter"),
            (true, true) => ("Disconnect", "Close the connection"),
        };
        let button = Button::new(RichText::new(label).strong())
            .fill(ui.visuals().selection.bg_fill)
            .min_size(egui::vec2(button_width, 28.0));
        if ui.add(button).on_hover_text(hint).clicked() {
            action = Some(if loading {
                Action::Cancel
            } else {
                Action::Send
            });
        }
        let save = Button::new(save_label).min_size(egui::vec2(save_width, 28.0));
        if ui
            .add_enabled(tab.is_changed() || tab.source.is_none(), save)
            .on_hover_text(match &tab.history {
                Some(_) => "Save as a new request (Ctrl+S)",
                None => "Ctrl+S",
            })
            .accessible_name(match &tab.history {
                Some(_) => "Save as new request",
                None => "Save request",
            })
            .clicked()
        {
            action = Some(Action::Save);
        }
        let code = Button::new("Code").min_size(egui::vec2(code_width, 28.0));
        if ui
            .add_enabled(!is_websocket, code)
            .on_hover_text("Copy as curl, JavaScript, Python, Rust or Go")
            .clicked()
        {
            action = Some(Action::ShowCode);
        }
    });
    preview(ui, &tab.request, context);
    action
}

fn is_websocket_url(url: &str) -> bool {
    let url = url.trim_start().to_ascii_lowercase();
    url.starts_with("ws://") || url.starts_with("wss://")
}

/// Switches between a request and a connection.
fn set_websocket(tab: &mut Tab, is_websocket: bool) {
    if tab.request.is_websocket() == is_websocket {
        return;
    }
    let new = if is_websocket {
        Body::WebSocket {
            messages: Vec::new(),
        }
    } else {
        Body::None
    };
    tab.request.body = convert(&tab.request.body, new);
    tab.section = Section::Body;
    tab.body_search.close();
    tab.folded_body.close();
    tab.check_json();
}

fn method_menu(ui: &mut Ui, tab: &mut Tab) {
    let mut choice = None;
    let is_websocket = tab.request.is_websocket();
    let label = tab.request.method_label().to_owned();
    let method = &mut tab.request.method;
    let dark = ui.visuals().dark_mode;
    let colored = |method: &str| {
        RichText::new(method)
            .strong()
            .color(theme::method_color(method, dark))
    };
    ComboBox::from_id_salt("method")
        .width(92.0)
        .height(400.0)
        .selected_text(colored(&label))
        // Clicking into the field for another method must not close the menu.
        .close_behavior(PopupCloseBehavior::CloseOnClickOutside)
        .show_ui(ui, |ui| {
            ui.set_min_width(150.0);
            for name in METHODS {
                if ui.selectable_label(label == name, colored(name)).clicked() {
                    name.clone_into(method);
                    choice = Some(false);
                    ui.close();
                }
            }
            if ui
                .selectable_label(is_websocket, colored("WS"))
                .on_hover_text("WebSocket")
                .clicked()
            {
                choice = Some(true);
                ui.close();
            }
            ui.separator();
            ui.horizontal(|ui| {
                ui.label("Other");
                let field = ui
                    .add(
                        egui::TextEdit::singleline(method)
                            .desired_width(f32::INFINITY)
                            .font(TextStyle::Monospace),
                    )
                    .accessible_name("Other method");
                if field.changed() {
                    *method = method.to_ascii_uppercase();
                    choice = Some(false);
                }
                if field.lost_focus() && ui.input(|input| input.key_pressed(egui::Key::Enter)) {
                    ui.close();
                }
            });
        })
        .response
        .accessible_name("Method");
    if let Some(choice) = choice {
        set_websocket(tab, choice);
    }
}

/// Shows the URL that is sent when it differs from the typed one.
fn preview(ui: &mut Ui, request: &Request, context: &Context) {
    if request.url.trim().is_empty() {
        return;
    }
    let Some(url) = context.preview_url(request) else {
        return;
    };
    if url.trim_end_matches('/') == request.url.trim().trim_end_matches('/') {
        return;
    }
    ui.add(egui::Label::new(RichText::new(url).small().weak()).truncate());
}

pub fn sections(ui: &mut Ui, tab: &mut Tab, context: &Context) -> Option<Action> {
    let mut action = None;
    let active = |rows: &[askpad_core::model::KeyValue]| {
        rows.iter()
            .filter(|row| row.enabled && !row.name.is_empty())
            .count()
    };
    let request = &tab.request;
    let is_websocket = request.is_websocket();
    if is_websocket && tab.section == Section::Extract {
        tab.section = Section::Body;
    }
    let labels = [
        (Section::Params, count("Params", active(&request.params))),
        (Section::Headers, count("Headers", active(&request.headers))),
        (
            Section::Auth,
            marked("Auth", !matches!(request.auth, Auth::Inherit | Auth::None)),
        ),
        (
            Section::Body,
            match &request.body {
                Body::WebSocket { messages } => count("Messages", messages.len()),
                body => marked("Body", !matches!(body, Body::None)),
            },
        ),
        (
            Section::Variables,
            count("Variables", request.variables.len()),
        ),
        (Section::Extract, count("Extract", request.captures.len())),
        (
            Section::Options,
            marked(
                "Options",
                request.options != askpad_core::model::Options::default(),
            ),
        ),
    ];
    ui.horizontal_wrapped(|ui| {
        for (section, label) in labels {
            // There is no single response to take values from.
            if section == Section::Extract && is_websocket {
                continue;
            }
            ui.selectable_value(&mut tab.section, section, label);
        }
    });
    ui.add_space(2.0);

    match tab.section {
        Section::Params => scrolled(ui, "params", |ui| {
            table(
                ui,
                "params",
                &mut tab.request.params,
                "Value",
                Secrets::None,
            );
        }),
        Section::Headers => scrolled(ui, "headers", |ui| {
            table(
                ui,
                "headers",
                &mut tab.request.headers,
                "Value",
                Secrets::None,
            );
        }),
        Section::Auth => scrolled(ui, "auth", |ui| {
            auth_editor(ui, &mut tab.request.auth, Some(&context.inherited_auth));
            action = token_panel::status(ui, context, &tab.request).map(Action::Token);
        }),
        Section::Body if is_websocket => action = message_editor(ui, tab),
        Section::Body => action = body_editor(ui, tab),
        Section::Variables => scrolled(ui, "variables", |ui| {
            ui.weak("Only for this request. They win over the environment and the collection.");
            let secrets = if context.scopes.is_locked {
                Secrets::Locked
            } else {
                Secrets::Editable
            };
            table(
                ui,
                "variables",
                &mut tab.request.variables,
                "Value",
                secrets,
            );
        }),
        Section::Extract => scrolled(ui, "extract", |ui| {
            ui.weak("Puts parts of a successful response into variables, such as a token.");
            capture_editor(ui, &mut tab.request.captures);
        }),
        Section::Options => scrolled(ui, "options", |ui| options_editor(ui, &mut tab.request)),
    }
    action
}

fn count(label: &str, count: usize) -> String {
    if count == 0 {
        label.to_owned()
    } else {
        format!("{label} {count}")
    }
}

fn marked(label: &str, used: bool) -> String {
    if used {
        format!("{label} •")
    } else {
        label.to_owned()
    }
}

fn scrolled(ui: &mut Ui, id: &str, add_contents: impl FnOnce(&mut Ui)) {
    ScrollArea::vertical()
        .id_salt(id)
        .auto_shrink(false)
        .show(ui, add_contents);
}

pub fn auth_label(auth: &Auth) -> &'static str {
    match auth {
        Auth::Inherit => "Inherited",
        Auth::None => "No auth",
        Auth::Bearer { .. } => "Bearer token",
        Auth::Basic { .. } => "Basic",
        Auth::ApiKey { .. } => "API key",
        Auth::OAuth2(_) => "OAuth 2",
    }
}

/// `inherited` says where the auth comes from if this has none. Without it, that cannot be
/// chosen.
pub fn auth_editor(ui: &mut Ui, auth: &mut Auth, inherited: Option<&str>) {
    let choices = [
        Auth::Inherit,
        Auth::None,
        Auth::Bearer {
            token: String::new(),
        },
        Auth::Basic {
            username: String::new(),
            password: String::new(),
        },
        Auth::ApiKey {
            name: "X-API-Key".into(),
            value: String::new(),
            placement: ApiKeyPlacement::Header,
        },
        Auth::OAuth2(Box::<OAuth2>::default()),
    ];
    ComboBox::from_id_salt("auth")
        .width(150.0)
        .selected_text(auth_label(auth))
        .show_ui(ui, |ui| {
            for choice in choices.into_iter().skip(usize::from(inherited.is_none())) {
                let selected = std::mem::discriminant(auth) == std::mem::discriminant(&choice);
                if ui.selectable_label(selected, auth_label(&choice)).clicked() && !selected {
                    *auth = choice;
                }
            }
        })
        .response
        .accessible_name("Auth type");
    ui.add_space(4.0);
    let width = ui.available_width();
    match auth {
        Auth::Inherit => {
            ui.weak(inherited.unwrap_or_default());
        }
        Auth::None => {}
        Auth::Bearer { token } => {
            secret_field(ui, token, "Token", width).accessible_name("Token");
        }
        Auth::Basic { username, password } => {
            text_field(ui, username, "User name", width).accessible_name("User name");
            secret_field(ui, password, "Password", width).accessible_name("Password");
        }
        Auth::ApiKey {
            name,
            value,
            placement,
        } => {
            text_field(ui, name, "Name", width).accessible_name("Name of the key");
            secret_field(ui, value, "Value", width).accessible_name("Value of the key");
            ui.horizontal(|ui| {
                ui.label("Send in");
                ui.radio_value(placement, ApiKeyPlacement::Header, "Header");
                ui.radio_value(placement, ApiKeyPlacement::Query, "Query");
            });
        }
        Auth::OAuth2(settings) => token_panel::editor(ui, settings),
    }
}

fn body_label(body: &Body) -> &'static str {
    match body {
        Body::None => "No body",
        Body::Json { .. } => "JSON",
        Body::Text { .. } => "Text",
        Body::GraphQl { .. } => "GraphQL",
        Body::Form { .. } => "Form",
        Body::Multipart { .. } => "Multipart",
        Body::File { .. } => "File",
        Body::WebSocket { .. } => "WebSocket",
    }
}

/// Changes the type of a body and keeps its text where that makes sense.
fn convert(old: &Body, new: Body) -> Body {
    let text = match old {
        Body::Json { text } | Body::Text { text, .. } => text.clone(),
        Body::GraphQl { query, .. } => query.clone(),
        Body::WebSocket { messages } => messages
            .first()
            .map_or_else(String::new, |message| message.text.clone()),
        _ => String::new(),
    };
    match new {
        Body::Json { .. } => Body::Json { text },
        Body::Text { content_type, .. } => Body::Text { text, content_type },
        Body::GraphQl { variables, .. } => Body::GraphQl {
            query: text,
            variables,
        },
        Body::WebSocket { .. } => Body::WebSocket {
            messages: if text.is_empty() {
                Vec::new()
            } else {
                vec![Message {
                    text,
                    ..Message::default()
                }]
            },
        },
        other => other,
    }
}

fn message_editor(ui: &mut Ui, tab: &mut Tab) -> Option<Action> {
    let mut action = None;
    let is_open = tab.open_socket().is_some();
    let Body::WebSocket { messages } = &mut tab.request.body else {
        return None;
    };
    let before = tab.message;
    ui.horizontal_wrapped(|ui| {
        for (index, message) in messages.iter().enumerate() {
            let name = if message.name.is_empty() {
                format!("Message {}", index + 1)
            } else {
                message.name.clone()
            };
            ui.selectable_value(&mut tab.message, index, name);
        }
        let add = Button::new("+").frame(false);
        if !messages.is_empty()
            && ui
                .add(add)
                .on_hover_text("New message")
                .accessible_name("New message")
                .clicked()
        {
            messages.push(Message::default());
            tab.message = messages.len() - 1;
        }
        if find_button(ui) {
            tab.body_search.open(&["Message"]);
        }
        if let Some(message) = messages.get(tab.message) {
            let folded = &mut tab.folded_body;
            fold_button(ui, folded, "Message", &message.text, syntax_of(message));
        }
    });
    tab.message = tab.message.min(messages.len().saturating_sub(1));
    if tab.message != before {
        tab.folded_body.close();
    }
    let is_blank = messages.is_empty();
    let mut blank = Message::default();
    let message = messages.get_mut(tab.message).unwrap_or(&mut blank);
    let mut remove = false;
    ui.horizontal(|ui| {
        let button_width = 116.0;
        let name_width = (ui.available_width() - button_width - 150.0).clamp(60.0, 220.0);
        text_field(ui, &mut message.name, "Name", name_width);
        ui.checkbox(&mut message.binary, "Binary")
            .on_hover_text("Write the data as Base64");
        if !is_blank {
            remove = remove_button(ui, "Remove message");
        }
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let send = Button::new(RichText::new("Send message").strong());
            if ui
                .add_enabled(is_open && !message.text.is_empty(), send)
                .on_hover_text("Ctrl+Enter")
                .on_disabled_hover_text("Connect first")
                .clicked()
            {
                action = Some(Action::SendMessage(tab.message));
            }
        });
    });
    let syntax = syntax_of(message);
    ui.push_id(tab.message, |ui| {
        let code = Code {
            name: "Message",
            hint: "{ \"type\": \"hello\" }",
            is_json: syntax.is_some(),
            problem: None,
        };
        let views = (&mut tab.body_search, &mut tab.folded_body);
        body_field(ui, &mut message.text, views, code, syntax);
    });
    if remove {
        messages.remove(tab.message);
        tab.folded_body.close();
    } else if is_blank && blank != Message::default() {
        messages.push(blank);
    }
    action
}

/// The syntax of a message if it can be folded.
fn syntax_of(message: &Message) -> Option<Syntax> {
    let is_json = !message.binary && json::check_template(&message.text).is_ok();
    is_json.then_some(Syntax::Json)
}

/// Shows an editor or its folded view. Returns whether the text was changed.
fn body_field(
    ui: &mut Ui,
    text: &mut String,
    (search, folded): (&mut BodySearch, &mut FoldedBody),
    code: Code,
    syntax: Option<Syntax>,
) -> bool {
    !folded.show(ui, text, search, code, syntax) && code_field(ui, text, search, code).changed()
}

fn fold_button(
    ui: &mut Ui,
    folded: &mut FoldedBody,
    editor: &'static str,
    text: &str,
    syntax: Option<Syntax>,
) {
    if syntax.is_none() {
        return;
    }
    let is_open = folded.is_open(editor);
    let button = Button::new("Fold").selected(is_open);
    let button = ui
        .add_enabled(is_open || text.contains('\n'), button)
        .on_hover_text("Fold objects and lists. You can only read the text there.")
        .on_disabled_hover_text("Only a text with several lines can be folded")
        .accessible_name(format!("Fold: {editor}"));
    if button.clicked() {
        folded.toggle(editor);
    }
}

fn find_button(ui: &mut Ui) -> bool {
    ui.button("Find")
        .on_hover_text("Ctrl+F while the cursor is in the text")
        .accessible_name("Search the body")
        .clicked()
}

/// The syntax of a text if it is YAML.
fn yaml(content_type: &str) -> Option<Syntax> {
    let syntax = Syntax::of_content_type(content_type);
    Some(syntax).filter(|syntax| *syntax == Syntax::Yaml)
}

fn body_editor(ui: &mut Ui, tab: &mut Tab) -> Option<Action> {
    let mut action = None;
    let mut changed = false;
    ui.horizontal(|ui| {
        let choices = [
            Body::None,
            Body::Json {
                text: String::new(),
            },
            Body::Text {
                text: String::new(),
                content_type: "text/plain".into(),
            },
            Body::GraphQl {
                query: String::new(),
                variables: String::new(),
            },
            Body::Form { fields: Vec::new() },
            Body::Multipart { parts: Vec::new() },
            Body::File {
                path: String::new(),
                content_type: String::new(),
            },
        ];
        let body = &mut tab.request.body;
        ComboBox::from_id_salt("body")
            .width(110.0)
            .height(300.0)
            .selected_text(body_label(body))
            .show_ui(ui, |ui| {
                for choice in choices {
                    let selected = std::mem::discriminant(body) == std::mem::discriminant(&choice);
                    if ui.selectable_label(selected, body_label(&choice)).clicked() && !selected {
                        *body = convert(body, choice);
                        tab.body_search.close();
                        tab.folded_body.close();
                        changed = true;
                    }
                }
            })
            .response
            .accessible_name("Body type");
        match body {
            Body::Json { text } => {
                // Formatting in every frame would take too long for a large body.
                let is_valid = tab.json_problem.is_none() && !text.trim().is_empty();
                if ui.add_enabled(is_valid, Button::new("Format")).clicked()
                    && let Ok(formatted) = json::format_template(text)
                {
                    *text = formatted;
                    changed = true;
                }
            }
            Body::Text { content_type, .. } => {
                let width = (ui.available_width() - 110.0).min(260.0);
                text_field(ui, content_type, "Content type", width);
            }
            _ => {}
        }
        let editors: &[_] = match body {
            Body::Json { .. } => &["JSON body"],
            Body::Text { .. } => &["Text body"],
            Body::GraphQl { .. } => &["GraphQL query", "GraphQL variables"],
            _ => &[],
        };
        if !editors.is_empty() && find_button(ui) {
            tab.body_search.open(editors);
        }
        let folded = &mut tab.folded_body;
        folded.keep_only(editors);
        match body {
            Body::Json { text } => fold_button(ui, folded, "JSON body", text, Some(Syntax::Json)),
            Body::Text { text, content_type } => {
                fold_button(ui, folded, "Text body", text, yaml(content_type));
            }
            _ => {}
        }
        if let Some(problem) = &tab.json_problem {
            let color = theme::warning(ui.visuals().dark_mode);
            ui.add(egui::Label::new(RichText::new(&problem.text).color(color)).truncate());
        }
    });

    let problem = tab.json_problem.as_ref().and_then(|problem| problem.line);
    let (search, folded) = (&mut tab.body_search, &mut tab.folded_body);
    match &mut tab.request.body {
        Body::None | Body::WebSocket { .. } => {}
        Body::Json { text } => {
            let code = Code {
                name: "JSON body",
                hint: "{ \"name\": \"value\" }",
                is_json: true,
                problem,
            };
            changed |= body_field(ui, text, (search, folded), code, Some(Syntax::Json));
        }
        Body::Text { text, content_type } => {
            let code = Code {
                name: "Text body",
                ..Code::default()
            };
            let syntax = yaml(content_type);
            changed |= body_field(ui, text, (search, folded), code, syntax);
        }
        Body::GraphQl { query, variables } => {
            egui::Panel::bottom("graphql-variables")
                .resizable(true)
                .default_size(130.0)
                .min_size(60.0)
                .frame(egui::Frame::NONE)
                .show(ui, |ui| {
                    ui.add_space(4.0);
                    let syntax = Some(Syntax::Json);
                    ui.horizontal(|ui| {
                        ui.label("Variables");
                        fold_button(ui, folded, "GraphQL variables", variables, syntax);
                    });
                    let code = Code {
                        name: "GraphQL variables",
                        hint: "{ \"id\": 1 }",
                        is_json: true,
                        problem,
                    };
                    changed |= body_field(ui, variables, (&mut *search, folded), code, syntax);
                });
            let code = Code {
                name: "GraphQL query",
                hint: "query { me { id } }",
                ..Code::default()
            };
            changed |= code_field(ui, query, search, code).changed();
        }
        Body::Form { fields } => scrolled(ui, "form", |ui| {
            table(ui, "form", fields, "Value", Secrets::None);
        }),
        Body::Multipart { parts } => scrolled(ui, "multipart", |ui| {
            action = multipart_editor(ui, parts);
        }),
        Body::File { path, content_type } => {
            ui.horizontal(|ui| {
                let width = ui.available_width() - 90.0;
                text_field(ui, path, "Path of the file", width);
                if ui.button("Choose…").clicked() {
                    action = Some(Action::ChooseBodyFile);
                }
            });
            let width = ui.available_width();
            text_field(
                ui,
                content_type,
                "Content type (chosen from the name)",
                width,
            );
        }
    }
    if changed {
        tab.check_json();
    }
    action
}

fn multipart_editor(ui: &mut Ui, parts: &mut Vec<Part>) -> Option<Action> {
    let mut action = None;
    let mut removed = None;
    let count = parts.len();
    for index in 0..=count {
        let is_blank = index == count;
        let mut blank = Part::default();
        let part = if is_blank {
            &mut blank
        } else {
            &mut parts[index]
        };
        let before = part.clone();
        ui.push_id(index, |ui| {
            ui.horizontal(|ui| {
                ui.add_enabled_ui(!is_blank, |ui| {
                    ui.checkbox(&mut part.enabled, "")
                        .accessible_name("Use this field")
                });
                let space = ui.available_width() - 34.0;
                let name_width = (space * 0.3).floor();
                text_field(ui, &mut part.name, "Name", name_width);
                let is_file = matches!(part.value, PartValue::File(_));
                ComboBox::from_id_salt("kind")
                    .width(54.0)
                    .selected_text(if is_file { "File" } else { "Text" })
                    .show_ui(ui, |ui| {
                        if ui.selectable_label(!is_file, "Text").clicked() && is_file {
                            part.value = PartValue::Text(String::new());
                        }
                        if ui.selectable_label(is_file, "File").clicked() && !is_file {
                            part.value = PartValue::File(String::new());
                        }
                    })
                    .response
                    .accessible_name("Field type");
                let rest = ui.available_width() - 28.0;
                match &mut part.value {
                    PartValue::Text(text) => {
                        text_field(ui, text, "Value", rest);
                    }
                    PartValue::File(path) => {
                        text_field(ui, path, "Path", rest - 76.0);
                        if ui.add_enabled(!is_blank, Button::new("Choose…")).clicked() {
                            action = Some(Action::ChoosePartFile(index));
                        }
                    }
                }
                if !is_blank && remove_button(ui, "Remove field") {
                    removed = Some(index);
                }
            });
        });
        if is_blank && blank != before {
            parts.push(blank);
        }
    }
    if let Some(index) = removed {
        parts.remove(index);
    }
    action
}

fn capture_editor(ui: &mut Ui, captures: &mut Vec<Capture>) {
    let mut removed = None;
    let count = captures.len();
    for index in 0..=count {
        let is_blank = index == count;
        let mut blank = Capture::default();
        let capture = if is_blank {
            &mut blank
        } else {
            &mut captures[index]
        };
        ui.push_id(index, |ui| {
            ui.horizontal(|ui| {
                ui.add_enabled_ui(!is_blank, |ui| {
                    ui.checkbox(&mut capture.enabled, "")
                        .accessible_name("Use this rule")
                });
                let space = ui.available_width() - 34.0;
                let name_width = (space * 0.32).floor();
                text_field(ui, &mut capture.variable, "Variable", name_width);
                let is_header = matches!(capture.source, CaptureSource::Header(_));
                ComboBox::from_id_salt("source")
                    .width(66.0)
                    .selected_text(if is_header { "Header" } else { "Body" })
                    .show_ui(ui, |ui| {
                        if ui.selectable_label(!is_header, "Body").clicked() && is_header {
                            capture.source = CaptureSource::Body(String::new());
                        }
                        if ui.selectable_label(is_header, "Header").clicked() && !is_header {
                            capture.source = CaptureSource::Header(String::new());
                        }
                    })
                    .response
                    .accessible_name("Taken from");
                let rest = ui.available_width() - 28.0;
                match &mut capture.source {
                    CaptureSource::Body(path) => text_field(ui, path, "$.data.token", rest),
                    CaptureSource::Header(name) => text_field(ui, name, "X-Token", rest),
                };
                if !is_blank && remove_button(ui, "Remove rule") {
                    removed = Some(index);
                }
            });
        });
        if is_blank && blank != Capture::default() {
            captures.push(blank);
        }
    }
    if let Some(index) = removed {
        captures.remove(index);
    }
}

fn options_editor(ui: &mut Ui, request: &mut Request) {
    let options = &mut request.options;
    ui.checkbox(&mut options.follow_redirects, "Follow redirects");
    if options.follow_redirects {
        ui.indent("redirects", |ui| {
            ui.checkbox(
                &mut options.redirect_secrets,
                "Send secrets to other servers",
            )
            .on_hover_text(
                "Tokens, passwords, keys and cookies that you typed. Without this, a redirect to \
                 another server does not get them. Cookies of the collection only go to their own server.",
            );
            if options.redirect_secrets {
                ui.colored_label(
                    theme::warning(ui.visuals().dark_mode),
                    "Every server that a redirect leads to can read the secrets of this request.",
                );
            }
        });
    }
    ui.checkbox(&mut options.use_cookies, "Send and keep cookies")
        .on_hover_text("The cookies of the collection. A Cookie header replaces them.");
    ui.checkbox(&mut options.verify_certificates, "Check certificates");
    if !options.verify_certificates {
        ui.colored_label(
            theme::warning(ui.visuals().dark_mode),
            "Anyone on the network path can read and change this request.",
        );
    }
    ui.horizontal(|ui| {
        ui.label("Timeout");
        ui.add(
            DragValue::new(&mut options.timeout_seconds)
                .range(0..=86_400)
                .custom_formatter(|value, _| {
                    if value == 0.0 {
                        "none".into()
                    } else {
                        format!("{value} s")
                    }
                }),
        )
        .accessible_name("Timeout in seconds");
    });
}
