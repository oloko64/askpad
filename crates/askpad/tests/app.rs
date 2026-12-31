use std::{
    ops::Range,
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};

use askpad::{app::App, window_size::WindowSize};
use askpad_core::{
    bundle::{Bundle, Encrypted, Item, Settings},
    key_store::{Failure, MemoryKeyStore},
    local::{LocalStore, PREFERENCES_FILE},
    model::{
        ApiKeyPlacement, Auth, Body, Capture, CaptureSource, Collection, Environment, Grant,
        KeyValue, Message, OAuth2, Part, PartValue, Request, Variable,
    },
    storage::Store,
    sync::repository,
};
use eframe::egui::{
    Color32, Event, Id, Key, Modifiers, Rect, Shape, Vec2, ViewportEvent, ViewportId,
    accesskit::Role, pos2, text::CCursor, vec2,
};
use egui_kittest::{
    Harness,
    kittest::{AccessKitNode, By, NodeT, Queryable},
};
use futures_util::{SinkExt, StreamExt};
use rcgen::{
    BasicConstraints, CertificateParams, DistinguishedName, DnType, IsCa, Issuer, KeyPair,
};
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio_rustls::rustls::{
    RootCertStore, ServerConfig, crypto::aws_lc_rs, pki_types::PrivateKeyDer,
    server::WebPkiClientVerifier,
};
use wiremock::{Mock, MockServer, ResponseTemplate, matchers::any};

struct State {
    app: Option<App>,
    dir: TempDir,
    /// Tests must not touch the key store of the person who runs them.
    keys: Arc<MemoryKeyStore>,
    /// Tests must not ask GitHub. Nothing answers here, unless a test has a server.
    releases: String,
}

type TestHarness = Harness<'static, State>;

/// An app whose files are all in a temporary folder.
fn harness() -> TestHarness {
    harness_in(tempfile::tempdir().unwrap())
}

fn harness_in(dir: TempDir) -> TestHarness {
    harness_with_keys(dir, Arc::default())
}

fn harness_with_keys(dir: TempDir, keys: Arc<MemoryKeyStore>) -> TestHarness {
    let local = LocalStore::new(&dir.path().join("local"), keys.clone()).unwrap();
    if !local.path(PREFERENCES_FILE).exists() {
        let basics = serde_json::json!({ "collections_dir": dir.path().join("collections") });
        local.save_plain(PREFERENCES_FILE, &basics).unwrap();
    }
    let mut harness = Harness::builder()
        .with_max_steps(30)
        .with_size([1400.0, 800.0])
        .allow_missing_glyphs()
        .build_ui_state(
            move |ui, state: &mut State| {
                state
                    .app
                    .get_or_insert_with(|| {
                        let mut app = App::new(ui.ctx(), local.clone()).unwrap();
                        app.look_for_updates_at(state.releases.clone());
                        app
                    })
                    .ui(ui);
            },
            State {
                app: None,
                dir,
                keys,
                releases: "http://127.0.0.1:9".into(),
            },
        );
    // Until the key store answered, nothing is shown, or a window that also has "Quit".
    let start = Instant::now();
    let is_there = |harness: &TestHarness, label| harness.query_by_label(label).is_some();
    let is_ready = |harness: &TestHarness| {
        is_there(harness, "Preferences")
            || is_there(harness, "Quit") && !is_there(harness, "Please wait")
    };
    while !is_ready(&harness) {
        assert!(start.elapsed() < Duration::from_secs(15), "no start");
        harness.step();
        std::thread::sleep(Duration::from_millis(1));
    }
    harness.run_steps(3);
    harness
}

fn quit(harness: &mut TestHarness) {
    eframe::App::on_exit(harness.state_mut().app.as_mut().unwrap(), None);
}

fn restart(mut harness: TestHarness) -> TestHarness {
    quit(&mut harness);
    let state = harness.state_mut();
    let dir = std::mem::replace(&mut state.dir, tempfile::tempdir().unwrap());
    let keys = Arc::clone(&state.keys);
    harness_with_keys(dir, keys)
}

fn request(harness: &mut TestHarness) -> &mut Request {
    harness.state_mut().app.as_mut().unwrap().request_mut()
}

fn click(harness: &mut TestHarness, label: &str) {
    harness.get_by_label(label).click();
    // A request that is still running keeps the screen moving.
    harness.run_ok();
}

/// Replaces the text of a field.
fn fill(harness: &mut TestHarness, label: &str, text: &str) {
    harness
        .get_by(|node| node.label().as_deref() == Some(label) && node.role() != Role::Label)
        .focus();
    harness.run();
    harness.key_press_modifiers(Modifiers::COMMAND, Key::A);
    harness.event(Event::Paste(text.into()));
    harness.run();
}

fn choose(harness: &mut TestHarness, row: &str, item: &str) {
    harness.get_by_label(row).click_secondary();
    harness.run();
    click(harness, item);
}

fn create_collection(harness: &mut TestHarness, name: &str) {
    click(harness, "Create a collection");
    fill(harness, "Name", name);
    click(harness, "Create");
}

fn create_request(harness: &mut TestHarness, parent: &str, name: &str) {
    choose(harness, parent, "New request…");
    fill(harness, "Name", name);
    harness.key_press(Key::Enter);
    harness.run();
}

fn collection(harness: &TestHarness, name: &str) -> Store {
    Store::load(&harness.state().dir.path().join("collections").join(name)).unwrap()
}

fn names(harness: &TestHarness, collection_name: &str) -> Vec<String> {
    let store = collection(harness, collection_name);
    store.nodes().iter().map(|n| n.name().to_owned()).collect()
}

/// Runs frames until some text is on screen.
fn wait_for(harness: &mut TestHarness, text: &str) {
    let start = Instant::now();
    while harness.query_by_label_contains(text).is_none() {
        assert!(
            start.elapsed() < Duration::from_secs(15),
            "\"{text}\" did not appear"
        );
        std::thread::sleep(Duration::from_millis(10));
        harness.step();
    }
}

fn server(response: ResponseTemplate) -> (tokio::runtime::Runtime, MockServer) {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let server = runtime.block_on(async {
        let server = MockServer::start().await;
        Mock::given(any())
            .respond_with(response)
            .mount(&server)
            .await;
        server
    });
    (runtime, server)
}

#[test]
fn a_pasted_url_is_split_and_sent() {
    let (runtime, server) = server(ResponseTemplate::new(200).set_body_string("{\"a\":1}"));
    let mut harness = harness();
    request(&mut harness).url = String::new();
    harness.get_by_label("URL").focus();
    harness.step();
    harness.event(Event::Paste(format!("{}/users?page=2", server.uri())));
    harness.step();
    let request = request(&mut harness);
    assert_eq!(request.url, format!("{}/users", server.uri()));
    assert_eq!(request.params, [KeyValue::new("page", "2")]);

    harness.key_press_modifiers(Modifiers::COMMAND, Key::Enter);
    wait_for(&mut harness, "200 OK");
    let received = runtime.block_on(server.received_requests()).unwrap();
    assert_eq!(received[0].url.query(), Some("page=2"));
}

#[test]
fn errors_are_shown() {
    let mut harness = harness();
    harness.get_by_label("Send").click();
    wait_for(&mut harness, "The URL is empty");
}

fn image_file(width: u32, height: u32) -> Vec<u8> {
    let mut bytes = std::io::Cursor::new(Vec::new());
    image::RgbaImage::new(width, height)
        .write_to(&mut bytes, image::ImageFormat::Png)
        .unwrap();
    bytes.into_inner()
}

#[test]
fn images_are_shown_and_fit_into_the_window() {
    for (width, height, is_smaller) in [(20, 10, false), (6000, 3000, true)] {
        let body = image_file(width, height);
        let (_runtime, server) = server(ResponseTemplate::new(200).set_body_raw(body, "image/png"));
        let mut harness = harness();
        request(&mut harness).url = server.uri();
        click(&mut harness, "Send");
        let name = format!("Image, PNG, {width} × {height}");
        wait_for(&mut harness, &name);
        harness.get_by_label(&format!("PNG, {width} × {height}"));
        let shown = harness.get_by_label(&name).rect();
        assert!((shown.width() / shown.height() - 2.0).abs() < 0.05);
        assert!(harness.ctx.content_rect().contains_rect(shown));
        assert_eq!(shown.width() < width as f32, is_smaller);
        assert!(harness.query_by_label_contains("Binary data").is_none());
        assert!(harness.query_by_label("Copy").is_none());
    }
}

#[test]
fn a_damaged_image_is_explained() {
    let mut body = image_file(20, 10);
    body.truncate(40);
    let (_runtime, server) = server(ResponseTemplate::new(200).set_body_raw(body, "image/png"));
    let mut harness = harness();
    request(&mut harness).url = server.uri();
    click(&mut harness, "Send");
    wait_for(&mut harness, "Binary data, image/png");
    harness.get_by_label_contains("The PNG image cannot be read");
    harness.get_by_label("Save");
}

#[test]
fn a_running_request_can_be_canceled() {
    let (_runtime, server) = server(ResponseTemplate::new(200).set_delay(Duration::from_secs(30)));
    let mut harness = harness();
    request(&mut harness).url = server.uri();
    harness.step();
    harness.get_by_label("Send").click();
    wait_for(&mut harness, "Cancel");
    harness.get_by_label("Request").click();
    wait_for(&mut harness, "user-agent");
    harness.get_by_label("Waiting").click();
    harness.get_by_label("Cancel").click();
    wait_for(&mut harness, "The request was canceled");
    click(&mut harness, "Request");
    harness.get_by_label(&format!("{}/", server.uri()));
}

/// `Harness::run` fails if a widget cannot be reached by name.
#[test]
fn every_editor_is_accessible() {
    let mut harness = harness();
    harness.run();
    for section in ["Params", "Headers", "Variables", "Extract", "Options"] {
        harness.get_by_label(section).click();
        harness.run();
    }

    harness.get_by_label("Auth").click();
    for auth in [
        Auth::Bearer { token: "x".into() },
        Auth::Basic {
            username: "a".into(),
            password: "b".into(),
        },
        Auth::ApiKey {
            name: "k".into(),
            value: "v".into(),
            placement: ApiKeyPlacement::Query,
        },
        Auth::Inherit,
    ] {
        request(&mut harness).auth = auth;
        harness.run();
    }

    harness.get_by_label("Body").click();
    let part = |value| Part {
        name: "part".into(),
        value,
        ..Part::default()
    };
    for body in [
        Body::Json { text: "{}".into() },
        Body::Text {
            text: String::new(),
            content_type: String::new(),
        },
        Body::GraphQl {
            query: "{ me }".into(),
            variables: "{}".into(),
        },
        Body::Form {
            fields: vec![KeyValue::new("a", "b")],
        },
        Body::Multipart {
            parts: vec![
                part(PartValue::Text("x".into())),
                part(PartValue::File("y".into())),
            ],
        },
        Body::File {
            path: String::new(),
            content_type: String::new(),
        },
    ] {
        request(&mut harness).body = body;
        harness.run();
    }
}

/// The rectangle of an editor of the body, with the part that is scrolled away.
fn editor(harness: &TestHarness, name: &str) -> Rect {
    let node = harness.get_by(|node| {
        node.label().as_deref() == Some(name) && node.role() == Role::MultilineTextInput
    });
    node.rect()
}

/// The numbers that are drawn next to the lines of an editor, with their place and color.
fn line_numbers(harness: &TestHarness, name: &str) -> Vec<(usize, Rect, Color32)> {
    let editor = editor(harness, name);
    let shapes = harness.output().shapes.iter();
    let numbers = shapes.filter_map(|clipped| match &clipped.shape {
        Shape::Text(text) if editor.contains_rect(text.visual_bounding_rect()) => {
            let number = text.galley.text().parse().ok()?;
            let color = text.galley.job.sections[0].format.color;
            let rect = Rect::from_min_size(text.pos, text.galley.size());
            rect.intersects(clipped.clip_rect)
                .then_some((number, rect, color))
        }
        _ => None,
    });
    numbers.collect()
}

fn show_body(harness: &mut TestHarness, body: Body) {
    let request = request(harness);
    let is_new = matches!(request.body, Body::None);
    let section = match body {
        Body::WebSocket { .. } => "Messages",
        _ => "Body",
    };
    request.body = body;
    if is_new {
        harness.run();
        harness.get_by_label_contains(section).click();
    }
    harness.run();
}

#[test]
fn every_text_body_has_line_numbers() {
    let mut harness = harness();
    let text = "a\n\nb".to_owned();
    let numbers = |harness: &TestHarness, name: &str| -> Vec<_> {
        let numbers = line_numbers(harness, name).into_iter();
        numbers.map(|(number, ..)| number).collect()
    };
    for (names, body) in [
        (vec!["JSON body"], Body::Json { text: text.clone() }),
        (
            vec!["Text body"],
            Body::Text {
                text: text.clone(),
                content_type: String::new(),
            },
        ),
        (
            vec!["GraphQL query", "GraphQL variables"],
            Body::GraphQl {
                query: text.clone(),
                variables: text.clone(),
            },
        ),
    ] {
        show_body(&mut harness, body);
        for name in names {
            assert_eq!(numbers(&harness, name), [1, 2, 3], "{name}");
        }
    }

    request(&mut harness).body = Body::WebSocket {
        messages: vec![Message {
            text,
            ..Message::default()
        }],
    };
    harness.run();
    assert_eq!(numbers(&harness, "Message"), [1, 2, 3]);
}

#[test]
fn a_line_has_one_number_wherever_it_is() {
    let mut harness = harness();
    let mut show = |text: String| {
        let content_type = String::new();
        show_body(&mut harness, Body::Text { text, content_type });
        line_numbers(&harness, "Text body")
    };
    assert_eq!(show(String::new()).len(), 1);
    assert_eq!(show("one".into()).len(), 1);
    assert_eq!(show("one\n".into()).len(), 2);

    let numbers = show(format!("{}\nend", "long ".repeat(100)));
    let [(1, first, _), (2, second, _)] = numbers[..] else {
        panic!("{numbers:?}");
    };
    assert!(second.top() > first.top() + 3.0 * first.height());

    // Only what is visible is drawn, and the space fits to the longest number.
    let numbers = show(vec!["line"; 1_000].join("\n"));
    assert!((20..100).contains(&numbers.len()), "{}", numbers.len());
    assert_eq!(numbers[0].0, 1);
    fill(&mut harness, "Text body", &vec!["line"; 1_000].join("\n"));
    let numbers = line_numbers(&harness, "Text body");
    let (last, rect, _) = numbers[numbers.len() - 1];
    assert_eq!(last, 1_000);
    assert!(numbers.len() < 100 && numbers[0].0 > 900);
    let left = editor(&harness, "Text body").left();
    assert!(rect.left() >= left + 5.0, "{rect:?} {left}");
}

#[test]
fn line_numbers_are_not_a_part_of_the_text() {
    let mut harness = harness();
    let text = "{\n  \"a\": 1\n}";
    show_body(&mut harness, Body::Json { text: text.into() });
    harness.get_by_label("JSON body").focus();
    harness.run();
    harness.key_press_modifiers(Modifiers::COMMAND, Key::A);
    harness.step();
    harness.event(Event::Copy);
    harness.step();
    assert_eq!(copied(&harness).as_deref(), Some(text));
    assert_eq!(value_of(&harness, "JSON body"), text);
}

#[test]
fn the_line_of_a_problem_is_marked() {
    let mut harness = harness();
    show_body(&mut harness, Body::Json { text: "{}".into() });
    let colors = |harness: &TestHarness, name: &str| -> Vec<_> {
        let numbers = line_numbers(harness, name).into_iter();
        numbers.map(|(.., color)| color).collect()
    };
    let usual = colors(&harness, "JSON body")[0];
    fill(&mut harness, "JSON body", "{\n  \"a\": 1,\n}\n");
    harness.get_by_label_contains("Line 3: ");
    let found = colors(&harness, "JSON body");
    assert_eq!(found.len(), 4);
    let marked: Vec<_> = (1..=4).filter(|line| found[line - 1] != usual).collect();
    assert_eq!(marked, [3]);

    fill(&mut harness, "JSON body", "{\n  \"a\": 1\n}\n");
    assert_eq!(colors(&harness, "JSON body"), [usual; 4]);

    let body = Body::GraphQl {
        query: "{\n  me\n}".into(),
        variables: String::new(),
    };
    show_body(&mut harness, body);
    fill(&mut harness, "GraphQL variables", "{\n  1\n}");
    assert_eq!(colors(&harness, "GraphQL query"), [usual; 3]);
    let found = colors(&harness, "GraphQL variables");
    assert!(found[0] == usual && found[1] != usual && found[2] == usual);
}

#[test]
fn any_method_can_be_typed() {
    let mut harness = harness();
    harness
        .get_by_role_and_label(Role::ComboBox, "Method")
        .click();
    harness.run();
    let field = harness.get_by_label("Other method").rect();
    assert!(field.width() >= 80.0, "{field:?}");
    harness.get_by_label("Other method").click();
    harness.run();
    fill(&mut harness, "Other method", "propfind");
    assert_eq!(request(&mut harness).method, "PROPFIND");
    harness.key_press(Key::Enter);
    harness.run();
    assert!(harness.query_by_label("Other method").is_none());

    harness
        .get_by_role_and_label(Role::ComboBox, "Method")
        .click();
    harness.run();
    click(&mut harness, "PATCH");
    assert_eq!(request(&mut harness).method, "PATCH");
    assert!(harness.query_by_label("Other method").is_none());
}

#[test]
fn requests_are_created_edited_and_saved() {
    let mut harness = harness();
    create_collection(&mut harness, "My API");
    create_request(&mut harness, "My API", "Login");
    fill(&mut harness, "URL", "https://a.io/login");
    assert_eq!(
        collection(&harness, "my-api")
            .request("login.json".as_ref())
            .unwrap()
            .value
            .url,
        ""
    );
    harness.key_press_modifiers(Modifiers::COMMAND, Key::S);
    harness.run();
    let store = collection(&harness, "my-api");
    let saved = store.request("login.json".as_ref()).unwrap();
    assert_eq!(saved.value.url, "https://a.io/login");

    // Everything is back after a restart, including what was not saved.
    fill(&mut harness, "URL", "https://a.io/draft");
    let mut harness = restart(harness);
    assert_eq!(request(&mut harness).url, "https://a.io/draft");
    harness.key_press_modifiers(Modifiers::COMMAND, Key::W);
    harness.run();
    click(&mut harness, "Discard changes");
    click(&mut harness, "Login");
    assert_eq!(request(&mut harness).url, "https://a.io/login");
}

#[test]
fn a_new_request_is_saved_into_a_folder() {
    let mut harness = harness();
    create_collection(&mut harness, "Api");
    choose(&mut harness, "Api", "New folder…");
    fill(&mut harness, "Name", "Users");
    click(&mut harness, "Create");

    fill(&mut harness, "URL", "https://a.io");
    click(&mut harness, "Save request");
    fill(&mut harness, "Name", "List");
    harness
        .get_by_role_and_label(Role::ComboBox, "Save in")
        .click();
    harness.run();
    click(&mut harness, "Api / Users");
    click(&mut harness, "Save");
    let store = collection(&harness, "api");
    let saved = store.request("users/list.json".as_ref()).unwrap();
    assert_eq!(saved.value.url, "https://a.io");
    harness.get_by_label("Tab List");
}

#[test]
fn a_broken_folder_is_marked_and_left_alone() {
    let mut harness = harness();
    create_collection(&mut harness, "Api");
    choose(&mut harness, "Api", "New folder…");
    fill(&mut harness, "Name", "Admin area");
    click(&mut harness, "Create");
    create_request(&mut harness, "Admin area", "List");
    let file = collection(&harness, "api")
        .root()
        .join("requests/admin-area/folder.json");
    let good = std::fs::read_to_string(&file).unwrap();
    std::fs::write(&file, "<<<<<<< ours").unwrap();
    harness.event(Event::WindowFocused(true));
    harness.run();

    harness.get_by_label("admin-area").click_secondary();
    harness.run();
    harness.get_by_label("Delete");
    for hidden in ["New request…", "New folder…", "Rename…", "Duplicate"] {
        assert!(harness.query_by_label(hidden).is_none(), "{hidden}");
    }
    harness.key_press(Key::Escape);
    harness.run();
    harness.get_by_label("admin-area").hover();
    wait_for(&mut harness, "folder.json cannot be read");

    // The requests inside still work.
    harness.get_by_label("List").click();
    harness.run();
    request(&mut harness).url = "a.io".into();
    harness.key_press_modifiers(Modifiers::COMMAND, Key::S);
    harness.run();
    let store = collection(&harness, "api");
    let saved = store.request("admin-area/list.json".as_ref()).unwrap();
    assert_eq!(saved.value.url, "a.io");
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "<<<<<<< ours");

    std::fs::write(&file, good).unwrap();
    harness.event(Event::WindowFocused(true));
    harness.run();
    harness.get_by_label("Admin area");
}

#[test]
fn a_folder_gives_its_settings_to_its_requests() {
    let (runtime, server) = server(ResponseTemplate::new(200));
    let mut harness = harness();
    create_collection(&mut harness, "Api");
    choose(&mut harness, "Api", "New folder…");
    fill(&mut harness, "Name", "Admin");
    harness.key_press(Key::Enter);
    harness.run();
    create_request(&mut harness, "Admin", "List");
    request(&mut harness).url = server.uri();
    harness.run();
    shortcut(&mut harness, Key::S);

    choose(&mut harness, "Admin", "Settings…");
    harness.get_by_label("From the collection, which has no auth");
    click(&mut harness, "Auth type");
    click(&mut harness, "Bearer token");
    fill(&mut harness, "Token", "hush-folder");
    harness.get_all_by_label("Headers").last().unwrap().click();
    harness.run();
    add_row(&mut harness, "X-Team", "admins");
    save_settings(&mut harness);
    wait_for(&mut harness, "so it is not in the file: {{token}}");
    assert_eq!(files_with(&harness, "hush"), [""; 0]);
    let mut harness = restart(harness);

    click(&mut harness, "Auth");
    harness.get_by_label("From folder \"Admin\": Bearer token");
    click(&mut harness, "Send");
    wait_for(&mut harness, "200 OK");
    let received = runtime.block_on(server.received_requests()).unwrap();
    assert_eq!(received[0].headers["authorization"], "Bearer hush-folder");
    assert_eq!(received[0].headers["x-team"], "admins");
    click(&mut harness, "Code");
    harness.get_by_label_contains("Bearer {{token}}");
    click(&mut harness, "Close");

    // Without the folder, the request would be sent with the auth of the collection.
    let store = collection(&harness, "api");
    let file = store.root().join("requests/admin/folder.json");
    let good = std::fs::read_to_string(&file).unwrap();
    std::fs::write(&file, "<<<<<<< ours").unwrap();
    harness.event(Event::WindowFocused(true));
    harness.run();
    click(&mut harness, "Send");
    wait_for(
        &mut harness,
        "The auth and headers of this request are not known",
    );
    click(&mut harness, "Code");
    let code = harness.query_by_label("Copy code");
    assert!(code.is_none());
    click(&mut harness, "Close");
    let received = runtime.block_on(server.received_requests()).unwrap();
    assert_eq!(received.len(), 1);
    std::fs::write(&file, good).unwrap();
    harness.event(Event::WindowFocused(true));
    harness.run();

    // Outside of the folder, it gets something else, so the user is told.
    click(&mut harness, "Admin");
    let from = harness.get_by_label("List").rect().center();
    let to = harness.get_by_label("Admin").rect();
    harness.drag_at(from);
    harness.run();
    harness.hover_at(from + eframe::egui::vec2(0.0, 12.0));
    harness.run();
    let target = eframe::egui::pos2(to.center().x, to.top() + 2.0);
    harness.hover_at(target);
    harness.run();
    harness.drop_at(target);
    harness.run();
    assert_eq!(names(&harness, "api"), ["List", "Admin"]);
    harness.get_by_label_contains("\"List\" gets other auth and headers now");
}

#[test]
fn the_settings_of_a_folder_do_not_replace_what_others_changed() {
    let mut harness = harness();
    create_collection(&mut harness, "Api");
    choose(&mut harness, "Api", "New folder…");
    fill(&mut harness, "Name", "Admin");
    harness.key_press(Key::Enter);
    harness.run();
    choose(&mut harness, "Admin", "Settings…");
    click(&mut harness, "Auth type");
    click(&mut harness, "No auth");
    let theirs = |auth: &mut Auth| {
        *auth = Auth::Basic {
            username: "them".into(),
            password: String::new(),
        }
    };
    let mut store = collection(&harness, "api");
    let folder = Path::new("admin");
    store
        .update_folder(folder, |folder| theirs(&mut folder.auth))
        .unwrap();
    save_settings(&mut harness);
    wait_for(&mut harness, "The folder was changed by another program");
    let file = store.root().join("requests/admin/folder.json");
    assert!(std::fs::read_to_string(&file).unwrap().contains("them"));
    click(&mut harness, "Cancel");
    choose(&mut harness, "Admin", "Settings…");
    harness.get_by_label("User name");
}

#[test]
fn items_are_renamed_duplicated_deleted_and_restored() {
    let mut harness = harness();
    create_collection(&mut harness, "Api");
    create_request(&mut harness, "Api", "One");
    choose(&mut harness, "One", "Rename…");
    fill(&mut harness, "Name", "First");
    harness.key_press(Key::Enter);
    harness.run();
    assert_eq!(names(&harness, "api"), ["First"]);
    harness.get_by_label("Tab First");

    choose(&mut harness, "First", "Duplicate");
    assert_eq!(names(&harness, "api"), ["First", "First copy"]);
    choose(&mut harness, "First", "Delete");
    assert_eq!(names(&harness, "api"), ["First copy"]);
    assert!(harness.query_by_label("Tab First").is_none());
    harness.get_by_label("Undo").click();
    harness.run_steps(3);
    assert_eq!(names(&harness, "api"), ["First", "First copy"]);
}

#[test]
fn deleted_items_can_be_restored_later() {
    let mut harness = harness();
    create_collection(&mut harness, "Api");
    create_request(&mut harness, "Api", "Login");
    choose(&mut harness, "Login", "Delete");
    assert_eq!(names(&harness, "api"), [""; 0]);
    let mut harness = restart(harness);
    click(&mut harness, "Preferences");
    click(&mut harness, "Deleted items…");
    click(&mut harness, "Restore Login");
    harness.get_by_label("Nothing was deleted");
    click(&mut harness, "Close");
    assert_eq!(names(&harness, "api"), ["Login"]);
}

/// Files outside of the collections that belong to a collection.
fn local_files_of(harness: &TestHarness, id: &str) -> usize {
    fn search(dir: &Path, id: &str) -> usize {
        let entries = std::fs::read_dir(dir).unwrap().map(|entry| entry.unwrap());
        entries
            .map(|entry| {
                let is_found = entry.path().display().to_string().contains(id);
                let inside = if entry.path().is_dir() {
                    search(&entry.path(), id)
                } else {
                    0
                };
                inside + usize::from(is_found)
            })
            .sum()
    }
    search(&harness.state().dir.path().join("local"), id)
}

fn delete_collection(harness: &mut TestHarness, name: &str) {
    choose(harness, name, "Delete…");
    harness.get_by_label("Delete collection?");
    harness.get_by_label("Delete collection").click();
    harness.run_steps(3);
}

/// Waits until the deletion cannot be undone any more.
fn wait_until_undo_is_gone(harness: &mut TestHarness) {
    let start = Instant::now();
    while harness.query_by_label("Undo").is_some() {
        assert!(start.elapsed() < Duration::from_secs(20), "still there");
        std::thread::sleep(Duration::from_millis(50));
        harness.step();
    }
    harness.step();
}

#[test]
fn a_collection_is_deleted_only_after_a_question_and_can_be_undone() {
    let (_runtime, server) = server(ResponseTemplate::new(200));
    let mut harness = harness_with_secrets(&server);
    let root = harness.state().dir.path().join("collections/api");
    let id = collection(&harness, "api").id().to_string();
    let files = local_files_of(&harness, &id);
    assert!(files > 1);

    choose(&mut harness, "api", "Delete…");
    harness.get_by_label_contains("\"api\" has 1 request and 0 environments.");
    harness.get_by_label_contains("1 open request has changes that are not saved.");
    harness.get_by_label_contains("The values of its secrets are deleted for good.");
    let shared = "The next push also deletes it";
    assert!(harness.query_by_label_contains(shared).is_none());
    click(&mut harness, "Cancel");
    assert!(root.join("requests/login.json").exists());

    delete_collection(&mut harness, "api");
    assert!(!root.exists());
    assert!(harness.query_by_label("api").is_none());
    // The draft stays.
    assert!(request(&mut harness).url.ends_with("/hush-draft"));
    harness.get_by_label("Undo").click();
    harness.run_steps(3);
    assert_eq!(names(&harness, "api"), ["login"]);
    let state = local_state(&harness, "api");
    assert_eq!(state.values["collection"]["token"], "hush-secret");

    // Nothing is deleted later, also not at the end.
    let harness = restart(harness);
    assert_eq!(local_files_of(&harness, &id), files);
}

#[test]
fn the_local_data_of_a_collection_goes_when_undo_does() {
    let mut harness = harness_with_own_secret();
    click(&mut harness, "Add");
    click(&mut harness, "New collection…");
    fill(&mut harness, "Name", "other");
    click(&mut harness, "Create");
    let id = collection(&harness, "api").id().to_string();
    let other = collection(&harness, "other").id().to_string();
    choose(&mut harness, "other", "Settings…");
    add_row(&mut harness, "key", "hush-other");
    click(&mut harness, "Save");
    delete_collection(&mut harness, "api");
    assert!(local_files_of(&harness, &id) > 0);
    wait_until_undo_is_gone(&mut harness);
    assert_eq!(local_files_of(&harness, &id), 0);
    assert!(local_files_of(&harness, &other) > 0);

    click(&mut harness, "Preferences");
    click(&mut harness, "Deleted items…");
    harness.get_by_label("Collection");
    click(&mut harness, "Restore api");
    harness.get_by_label("Nothing was deleted");
    click(&mut harness, "Close");
    assert_eq!(names(&harness, "api"), ["one"]);
    click(&mut harness, "one");
    let variable = &request(&mut harness).variables[0];
    assert_eq!((&*variable.name, &*variable.value), ("token", ""));
}

#[test]
fn a_running_request_leaves_nothing_behind_for_a_deleted_collection() {
    let slow = ResponseTemplate::new(200).set_delay(Duration::from_secs(1));
    let (_runtime, server) = server(slow);
    let mut harness = harness_with_own_secret();
    let id = collection(&harness, "api").id().to_string();
    request(&mut harness).url = server.uri();
    harness.run();
    click(&mut harness, "Send");
    harness.get_by_label("api").click_secondary();
    harness.run_steps(3);
    harness.get_by_label("Delete…").click();
    harness.run_steps(3);
    harness.get_by_label("Delete collection").click();
    harness.run_steps(3);
    assert!(harness.query_by_label("Undo").is_some());
    wait_for(&mut harness, "200");
    quit(&mut harness);
    assert_eq!(local_files_of(&harness, &id), 0);
    // It is kept as a request outside of a collection.
    let outside = "00000000-0000-0000-0000-000000000000";
    assert!(local_files_of(&harness, outside) > 0);
}

#[test]
fn an_interrupted_deletion_is_finished_at_the_next_start() {
    for is_interrupted in [true, false] {
        let mut harness = harness_with_own_secret();
        let id = collection(&harness, "api").id().to_string();
        delete_collection(&mut harness, "api");
        assert!(local_files_of(&harness, &id) > 0);
        if is_interrupted {
            let state = harness.state_mut();
            let dir = std::mem::replace(&mut state.dir, tempfile::tempdir().unwrap());
            harness = harness_with_keys(dir, Arc::clone(&state.keys));
        } else {
            quit(&mut harness);
        }
        assert_eq!(local_files_of(&harness, &id), 0);
    }
}

#[test]
fn a_missing_collection_keeps_its_local_data() {
    let harness = harness_with_own_secret();
    let id = collection(&harness, "api").id().to_string();
    let root = harness.state().dir.path().join("collections/api");
    let files = local_files_of(&harness, &id);
    std::fs::rename(&root, harness.state().dir.path().join("elsewhere")).unwrap();
    let harness = restart(restart(harness));
    assert_eq!(local_files_of(&harness, &id), files);
}

#[test]
fn a_collection_is_not_deleted_while_the_secrets_are_locked() {
    let mut harness = harness_with_own_secret();
    set_password(&mut harness);
    let mut harness = restart(harness);
    click(&mut harness, "Continue without secrets");
    harness.get_by_label("api").click_secondary();
    harness.run();
    assert!(!is_enabled(&harness, "Delete…"));
    assert!(is_enabled(&harness, "Close"));
}

#[test]
fn deleting_a_shared_collection_warns_about_the_next_push() {
    let (mut harness, folder, _) = connected_harness();
    choose(&mut harness, "api", "Delete…");
    harness.get_by_label_contains("The next push also deletes it for everybody");
    click(&mut harness, "Delete collection");
    assert!(!folder.join("api").exists());
    assert!(folder.join(".git").exists());
}

/// A server that only answers clients with a certificate. Returns its address, and the
/// certificate and key of such a client.
fn server_for_certificates() -> (tokio::runtime::Runtime, String, [String; 2]) {
    let mut params = CertificateParams::new([]).unwrap();
    params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    let key = KeyPair::generate().unwrap();
    let authority = params.self_signed(&key).unwrap();
    let issuer = Issuer::new(params, key);
    let mut params = CertificateParams::new([]).unwrap();
    params.distinguished_name = DistinguishedName::new();
    params.distinguished_name.push(DnType::CommonName, "Anna");
    let key = KeyPair::generate().unwrap();
    let client = params.signed_by(&key, &issuer).unwrap();

    let own = rcgen::generate_simple_self_signed(["localhost".to_owned()]).unwrap();
    let private = PrivateKeyDer::try_from(own.signing_key.serialize_der()).unwrap();
    let provider = Arc::new(aws_lc_rs::default_provider());
    let mut roots = RootCertStore::empty();
    roots.add(authority.der().clone()).unwrap();
    let verifier = WebPkiClientVerifier::builder_with_provider(roots.into(), provider.clone());
    let config = ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_client_cert_verifier(verifier.build().unwrap())
        .with_single_cert(vec![own.cert.der().clone()], private)
        .unwrap();
    let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(config));
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0");
    let listener = runtime.block_on(listener).unwrap();
    let port = listener.local_addr().unwrap().port();
    runtime.spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let acceptor = acceptor.clone();
            tokio::spawn(async move {
                let mut buffer = [0; 4096];
                let mut stream = match acceptor.accept(stream).into_fallible().await {
                    Ok(stream) => stream,
                    Err((_, mut stream)) => {
                        // Windows loses the alert if the server closes the connection first.
                        while stream.read(&mut buffer).await.is_ok_and(|count| count > 0) {}
                        return;
                    }
                };
                if stream.read(&mut buffer).await.is_ok_and(|count| count > 0) {
                    let answer =
                        b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
                    let _ = stream.write_all(answer).await;
                    let _ = stream.shutdown().await;
                    let _ = stream.read(&mut buffer).await;
                }
            });
        }
    });
    let address = format!("https://localhost:{port}");
    (runtime, address, [client.pem(), key.serialize_pem()])
}

/// The response has a button with the same name behind the window.
fn save_settings(harness: &mut TestHarness) {
    harness.get_all_by_label("Save").last().unwrap().click();
    harness.run_ok();
}

#[test]
fn a_client_certificate_is_added_used_and_never_readable() {
    let (runtime, address, [certificate, key]) = server_for_certificates();
    let files = tempfile::tempdir().unwrap();
    let path = |name: &str| files.path().join(name).display().to_string();
    std::fs::write(path("anna.pem"), certificate).unwrap();
    std::fs::write(path("anna.key"), &key).unwrap();
    std::fs::write(
        path("other.key"),
        KeyPair::generate().unwrap().serialize_pem(),
    )
    .unwrap();

    let mut harness = harness();
    create_collection(&mut harness, "api");
    create_request(&mut harness, "api", "Secure");
    let sent = request(&mut harness);
    sent.url.clone_from(&address);
    sent.options.verify_certificates = false;
    harness.run();
    click(&mut harness, "Send");
    wait_for(&mut harness, "localhost requires a client certificate");
    harness.get_by_label_contains("Add or check yours in its settings");
    click(&mut harness, "Save request");

    choose(&mut harness, "api", "Settings…");
    add_row(&mut harness, "host", &address);
    click(&mut harness, "Certificates");
    click(&mut harness, "Add certificate…");
    fill(&mut harness, "Host", "{{host}}");
    fill(&mut harness, "Certificate file", &path("anna.pem"));
    fill(&mut harness, "Key file", &path("other.key"));
    click(&mut harness, "Save");
    harness.get_by_label("Use this certificate or go back first");
    click(&mut harness, "Use this certificate");
    wait_for(&mut harness, "The key does not belong to");
    fill(&mut harness, "Key file", &path("anna.key"));
    click(&mut harness, "Use this certificate");
    wait_for(
        &mut harness,
        "does not need \"anna.pem\", \"anna.key\" any more",
    );
    harness.get_by_label("Anna");
    click(&mut harness, "Save");

    let mut harness = restart(harness);
    let send_again = |harness: &mut TestHarness, expected: &str| {
        click(harness, "Send");
        wait_for(harness, expected);
    };
    send_again(&mut harness, "200 OK");
    click(&mut harness, "Code");
    harness.get_by_label_contains("--cert client.pem --key client.key");
    click(&mut harness, "Close");
    let encoded = key.lines().nth(1).unwrap();
    for text in [encoded, "PRIVATE KEY", "BEGIN CERTIFICATE"] {
        assert_eq!(files_with(&harness, text), [""; 0], "{text}");
    }

    choose(&mut harness, "api", "Settings…");
    click(&mut harness, "Certificates");
    click(&mut harness, "Use Anna");
    save_settings(&mut harness);
    send_again(&mut harness, "localhost requires a client certificate");

    set_password(&mut harness);
    let mut harness = restart(harness);
    click(&mut harness, "Continue without secrets");
    click(&mut harness, "Secure");
    send_again(&mut harness, "Unlock your secrets first, so askpad can use");
    choose(&mut harness, "api", "Settings…");
    click(&mut harness, "Certificates");
    harness.get_by_label("Unlock your secrets to see and change the certificates.");
    click(&mut harness, "Cancel");
    click(&mut harness, "Unlock…");
    fill(&mut harness, "Password", PASSWORD);
    click(&mut harness, "Unlock");
    let start = Instant::now();
    while harness.query_by_label("Forgot password…").is_some() {
        assert!(start.elapsed() < Duration::from_secs(15), "still locked");
        std::thread::sleep(Duration::from_millis(10));
        harness.step();
    }
    harness.run_ok();
    choose(&mut harness, "api", "Settings…");
    click(&mut harness, "Certificates");
    click(&mut harness, "Use Anna");
    save_settings(&mut harness);
    send_again(&mut harness, "200 OK");

    choose(&mut harness, "api", "Settings…");
    click(&mut harness, "Certificates");
    click(&mut harness, "Remove Anna");
    save_settings(&mut harness);
    send_again(&mut harness, "localhost requires a client certificate");
    drop(runtime);
}

#[test]
fn certificates_of_an_environment_are_deleted_with_it() {
    let mut harness = harness();
    create_collection(&mut harness, "api");
    let folder = harness.state().dir.path().join("collections/api");
    let mut store = Store::load(&folder).unwrap();
    store.create_environment(&Environment::new("Dev")).unwrap();
    let own = rcgen::generate_simple_self_signed(["Anna".to_owned()]).unwrap();
    let files = tempfile::tempdir().unwrap();
    let file = files.path().join("both.pem");
    std::fs::write(&file, own.cert.pem() + &own.signing_key.serialize_pem()).unwrap();

    let mut harness = restart(harness);
    choose(&mut harness, "api", "Settings…");
    click(&mut harness, "Certificates");
    click(&mut harness, "Add certificate…");
    fill(&mut harness, "Host", "a.io");
    fill(
        &mut harness,
        "Certificate file",
        &file.display().to_string(),
    );
    click(&mut harness, "Environment of the new certificate");
    harness.get_all_by_label("Dev").last().unwrap().click();
    harness.run();
    click(&mut harness, "Use this certificate");
    wait_for(&mut harness, "does not need \"both.pem\" any more");
    click(&mut harness, "Save");

    let local = harness.state().dir.path().join("local/certificates");
    assert_eq!(std::fs::read_dir(local).unwrap().count(), 1);
    choose(&mut harness, "api", "Settings…");
    click(&mut harness, "Dev");
    harness.get_by_label_contains("A certificate is only for this environment");
    click(&mut harness, "Delete environment");
    click(&mut harness, "Certificates");
    assert!(harness.query_by_label_contains("Remove ").is_none());
    click(&mut harness, "Save");
    choose(&mut harness, "api", "Settings…");
    click(&mut harness, "Certificates");
    assert!(harness.query_by_label_contains("Remove ").is_none());
}

#[test]
fn items_are_reordered_by_dragging() {
    let mut harness = harness();
    create_collection(&mut harness, "Api");
    for name in ["One", "Two", "Three"] {
        create_request(&mut harness, "Api", name);
    }
    let from = harness.get_by_label("One").rect().center();
    let to = harness.get_by_label("Three").rect();
    harness.drag_at(from);
    harness.run();
    harness.hover_at(from + eframe::egui::vec2(0.0, 12.0));
    harness.run();
    let target = eframe::egui::pos2(to.center().x, to.bottom() - 2.0);
    harness.hover_at(target);
    harness.run();
    harness.drop_at(target);
    harness.run();
    assert_eq!(names(&harness, "api"), ["Two", "Three", "One"]);
}

#[test]
fn closing_a_changed_tab_asks_first() {
    let mut harness = harness();
    fill(&mut harness, "URL", "https://a.io");
    harness.key_press_modifiers(Modifiers::COMMAND, Key::W);
    harness.run();
    click(&mut harness, "Cancel");
    assert_eq!(request(&mut harness).url, "https://a.io");
    harness.key_press_modifiers(Modifiers::COMMAND, Key::W);
    harness.run();
    click(&mut harness, "Discard changes");
    assert_eq!(request(&mut harness).url, "");
}

/// Types into the last, empty row of the table on screen.
fn add_row(harness: &mut TestHarness, name: &str, value: &str) {
    for (hint, text) in [("Name", name), ("Value", value)] {
        let fields: Vec<_> = harness
            .get_all_by(|node| node.placeholder().is_some_and(|p| p.starts_with(hint)))
            .collect();
        // Typing the name adds a new empty row below.
        let index = fields.len() - if hint == "Name" { 1 } else { 2 };
        fields[index].focus();
        drop(fields);
        harness.run();
        harness.event(Event::Paste(text.into()));
        harness.run();
    }
}

#[test]
fn an_empty_variable_stops_the_request() {
    let (runtime, server) = server(ResponseTemplate::new(200));
    let mut harness = harness();
    *request(&mut harness) = Request {
        method: "DELETE".into(),
        url: format!("{}/users/{{{{id}}}}", server.uri()),
        variables: vec![Variable::new("id", "")],
        ..Request::default()
    };
    click(&mut harness, "Send");
    wait_for(&mut harness, "The variable {{id}} has no value yet");
    let received = |server: &MockServer| {
        let requests = runtime.block_on(server.received_requests()).unwrap();
        let paths = requests.iter().map(|request| request.url.path().to_owned());
        paths.collect::<Vec<_>>()
    };
    assert_eq!(received(&server), [""; 0]);

    request(&mut harness).variables[0].value = "7".into();
    click(&mut harness, "Send");
    wait_for(&mut harness, "200 OK");
    assert_eq!(received(&server), ["/users/7"]);
}

#[test]
fn malformed_json_is_only_sent_after_a_question() {
    let (runtime, server) = server(ResponseTemplate::new(200));
    let mut harness = harness();
    let received = || {
        let requests = runtime.block_on(server.received_requests()).unwrap();
        let bodies = requests.into_iter().map(|request| request.body);
        let bodies = bodies.map(|body| String::from_utf8(body).unwrap());
        bodies.collect::<Vec<_>>()
    };
    let wrong = "[\n  1,,\n  2\n]";
    *request(&mut harness) = Request {
        method: "POST".into(),
        url: server.uri(),
        ..Request::default()
    };
    show_body(&mut harness, Body::Json { text: wrong.into() });
    let warning = "The JSON body is not valid. Line 2: expected value";
    for count in 0..2 {
        click(&mut harness, "Send");
        wait_for(&mut harness, warning);
        assert_eq!(received(), vec![wrong; count]);
        click(&mut harness, "Send anyway");
        wait_for(&mut harness, "200 OK");
        assert_eq!(received(), vec![wrong; count + 1]);
    }
    shortcut(&mut harness, Key::Enter);
    wait_for(&mut harness, warning);
    fill(&mut harness, "JSON body", "[1]");
    click(&mut harness, "Send");
    wait_for(&mut harness, "200 OK");
    assert_eq!(received()[2..], ["[1]"]);

    // The note above the editor follows the content type.
    let content_type = "text/plain".into();
    let text = wrong.into();
    show_body(&mut harness, Body::Text { text, content_type });
    click(&mut harness, "Send");
    wait_for(&mut harness, "200 OK");
    assert_eq!(received()[3..], [wrong]);
    assert!(harness.query_by_label("Line 2: expected value").is_none());
    harness
        .get_by(|node| {
            node.role() == Role::TextInput && node.value().as_deref() == Some("text/plain")
        })
        .focus();
    harness.run();
    harness.key_press_modifiers(Modifiers::COMMAND, Key::A);
    harness.event(Event::Paste("application/problem+json".into()));
    harness.run();
    harness.get_by_label("Line 2: expected value");
    click(&mut harness, "Send");
    wait_for(&mut harness, warning);
    assert_eq!(received().len(), 4);
}

#[test]
fn variables_are_used_and_can_differ_per_environment() {
    let (runtime, server) = server(ResponseTemplate::new(200));
    let mut harness = harness();
    create_collection(&mut harness, "Api");
    create_request(&mut harness, "Api", "Login");
    fill(&mut harness, "URL", "{{host}}/x/{{id}}");
    click(&mut harness, "Send");
    wait_for(&mut harness, "{{host}} is not defined");
    harness.get_by_label("{{id}} is not defined");

    choose(&mut harness, "Api", "Settings…");
    add_row(&mut harness, "host", &server.uri());
    add_row(&mut harness, "id", "1");
    click(&mut harness, "Add environment");
    fill(&mut harness, "Environment name", "Dev");
    add_row(&mut harness, "id", "2");
    click(&mut harness, "Save");

    let store = collection(&harness, "api");
    let id = &store.environment("dev.json").unwrap().variables[0];
    assert!(id.secret && id.value.is_empty(), "{id:?}");

    // The first environment is selected when it is created.
    click(&mut harness, "Send");
    wait_for(&mut harness, "200 OK");
    harness
        .get_by_role_and_label(Role::ComboBox, "Environment")
        .click();
    harness.run();
    click(&mut harness, "No environment");
    click(&mut harness, "Send");
    wait_for(&mut harness, "200 OK");
    let received = runtime.block_on(server.received_requests()).unwrap();
    let paths: Vec<_> = received.iter().map(|r| r.url.path()).collect();
    assert_eq!(paths, ["/x/2", "/x/1"]);
}

#[test]
fn names_are_completed() {
    let mut harness = harness();
    request(&mut harness).variables =
        vec![Variable::new("bearer", "x"), Variable::new("host", "y")];
    harness.get_by_label("URL").focus();
    harness.run();
    harness.event(Event::Text("https://{{ho".into()));
    harness.run();
    harness.key_press(Key::Enter);
    harness.run();
    harness.event(Event::Text("/{{".into()));
    harness.run();
    harness.key_press(Key::ArrowDown);
    harness.run();
    harness.key_press(Key::Tab);
    harness.run();
    assert_eq!(request(&mut harness).url, "https://{{host}}/{{host}}");
    harness.event(Event::Text("{{b".into()));
    harness.run();
    harness.key_press(Key::Escape);
    harness.run();
    harness.event(Event::Text("e".into()));
    harness.run();
    assert_eq!(request(&mut harness).url, "https://{{host}}/{{host}}{{be");
}

/// Line numbers move the text to the right.
#[test]
fn names_are_completed_at_the_cursor_of_a_body() {
    let mut harness = harness();
    request(&mut harness).variables = vec![Variable::new("host", "y")];
    let text = String::new();
    show_body(&mut harness, Body::Json { text });
    fill(&mut harness, "JSON body", "{\n  \"a\": ");
    harness.event(Event::Text("{{ho".into()));
    harness.run();
    let numbers = line_numbers(&harness, "JSON body");
    let (_, number, _) = numbers[1];
    let name = harness.get_by_label_contains("host").rect();
    assert!(name.top() > number.bottom() && name.top() < number.bottom() + 30.0);
    // The name starts after nine characters.
    let cursor = number.right() + 10.0 + 9.0 * number.width();
    assert!((name.left() - cursor).abs() < 20.0, "{name:?} {cursor}");
    harness.key_press(Key::Enter);
    harness.run();
    assert_eq!(value_of(&harness, "JSON body"), "{\n  \"a\": {{host}}");
}

#[test]
fn built_in_variables_can_be_hidden_from_the_list() {
    let mut harness = harness();
    let type_name = |harness: &mut TestHarness| {
        fill(harness, "URL", "");
        harness.event(Event::Text("{{$uu".into()));
        harness.run();
        harness.query_by_label_contains("$uuid").is_some()
    };
    assert!(type_name(&mut harness));
    click(&mut harness, "Preferences");
    click(&mut harness, "Suggest built-in variables");
    harness.key_press(Key::Escape);
    harness.run();
    assert!(!type_name(&mut harness));

    // The choice is remembered.
    let mut harness = restart(harness);
    assert!(!type_name(&mut harness));
}

/// Changes a request like another program would.
fn change_on_disk(harness: &TestHarness, path: &str, url: &str) {
    let mut store = collection(harness, "api");
    let mut request = store.request(path.as_ref()).unwrap().value.clone();
    request.url = url.into();
    store.save_request(path.as_ref(), &request, false).unwrap();
}

#[test]
fn changes_of_other_programs_are_noticed() {
    let mut harness = harness();
    create_collection(&mut harness, "Api");
    create_request(&mut harness, "Api", "One");
    change_on_disk(&harness, "one.json", "https://theirs");
    harness.event(Event::WindowFocused(true));
    harness.run();
    assert_eq!(request(&mut harness).url, "https://theirs");

    // Own changes are kept until the user decides.
    fill(&mut harness, "URL", "https://ours");
    change_on_disk(&harness, "one.json", "https://theirs/2");
    harness.event(Event::WindowFocused(true));
    harness.run();
    assert_eq!(request(&mut harness).url, "https://ours");
    harness.key_press_modifiers(Modifiers::COMMAND, Key::S);
    harness.run();
    click(&mut harness, "Load from disk");
    assert_eq!(request(&mut harness).url, "https://theirs/2");

    fill(&mut harness, "URL", "https://ours");
    change_on_disk(&harness, "one.json", "https://theirs/3");
    harness.key_press_modifiers(Modifiers::COMMAND, Key::S);
    harness.run();
    click(&mut harness, "Keep mine");
    let url = |harness: &TestHarness| {
        let store = collection(harness, "api");
        store
            .request("one.json".as_ref())
            .unwrap()
            .value
            .url
            .clone()
    };
    assert_eq!(url(&harness), "https://ours");
}

#[test]
fn a_draft_survives_the_loss_of_its_file() {
    let mut harness = harness();
    create_collection(&mut harness, "Api");
    create_request(&mut harness, "Api", "One");
    fill(&mut harness, "URL", "https://ours");
    let file = harness.state().dir.path();
    let file = file.join("collections/api/requests/one.json");
    std::fs::remove_file(file).unwrap();
    harness.key_press_modifiers(Modifiers::COMMAND, Key::S);
    harness.run();
    assert_eq!(names(&harness, "api"), [""; 0]);
    click(&mut harness, "Save");
    assert_eq!(names(&harness, "api"), ["One"]);
}

#[test]
fn a_request_is_shown_as_code() {
    let mut harness = harness();
    request(&mut harness).url = "https://a.io/{{id}}".into();
    request(&mut harness).variables = vec![Variable::new("id", "7")];
    harness.run();
    let copy = |harness: &mut TestHarness| {
        harness.get_by_label("Copy code").click();
        let mut code = None;
        for _ in 0..4 {
            harness.step();
            let commands = &harness.output().platform_output.commands;
            let copied = commands.iter().find_map(|command| match command {
                eframe::egui::OutputCommand::CopyText(text) => Some(text.clone()),
                _ => None,
            });
            code = code.or(copied);
        }
        code.unwrap()
    };
    click(&mut harness, "Code");
    click(&mut harness, "Go");
    let code = copy(&mut harness);
    assert!(code.contains("https://a.io/{{id}}"), "{code}");

    // The language is remembered, but not that values were filled in.
    click(&mut harness, "Code");
    click(&mut harness, "Fill in variables");
    let code = copy(&mut harness);
    assert!(
        code.contains("package main") && code.contains("https://a.io/7"),
        "{code}"
    );
    click(&mut harness, "Code");
    let code = copy(&mut harness);
    assert!(code.contains("https://a.io/{{id}}"), "{code}");
}

#[test]
fn a_curl_command_becomes_a_request() {
    let mut harness = harness();
    let command = "curl 'https://a.io/users?page=2' \\\n  -H 'X-A: 1' \\\n  -d 'a=1'";
    harness.get_by_label("URL").focus();
    harness.run();
    harness.event(Event::Paste(command.into()));
    harness.run();
    let imported = request(&mut harness).clone();
    assert_eq!(imported.url, "https://a.io/users");
    assert_eq!(imported.method, "POST");
    assert_eq!(imported.headers, [KeyValue::new("X-A", "1")]);

    harness.get_by_label("Add").click();
    harness.run();
    click(&mut harness, "Paste curl command…");
    fill(&mut harness, "Command", "curl a.io/second");
    click(&mut harness, "Import");
    assert_eq!(request(&mut harness).url, "http://a.io/second");
    harness.get_by_label("Tab users");
}

#[test]
fn a_token_from_a_response_is_used_by_the_next_request() {
    let body = r#"{"data":{"token":"abc123"}}"#;
    let (runtime, server) = server(ResponseTemplate::new(200).set_body_string(body));
    let mut harness = harness();
    create_collection(&mut harness, "Api");
    create_request(&mut harness, "Api", "Login");
    request(&mut harness).url = server.uri();
    let rule = |variable: &str, path: &str| Capture {
        variable: variable.into(),
        source: CaptureSource::Body(path.into()),
        enabled: true,
    };
    request(&mut harness).captures = vec![rule("bearer", "data.token"), rule("no", "nope")];
    click(&mut harness, "Send");
    wait_for(&mut harness, "✔ bearer");
    harness.get_by_label_contains("⚠ no: The body has nothing at $.nope");

    // A tab that was never saved uses the same collection.
    click(&mut harness, "New tab");
    request(&mut harness).url = server.uri();
    request(&mut harness).auth = Auth::Bearer {
        token: "{{bearer}}".into(),
    };
    click(&mut harness, "Send");
    wait_for(&mut harness, "200 OK");
    let received = runtime.block_on(server.received_requests()).unwrap();
    assert_eq!(received[1].headers["authorization"], "Bearer abc123");
    // The value is not in the files that are shared.
    let store = collection(&harness, "api");
    assert_eq!(store.collection().variables, []);
}

/// A place in a row of the body, some characters after the line number.
fn point_in_body(harness: &TestHarness, part: &str, row: usize) -> eframe::egui::Pos2 {
    let rect = harness.get_by_label_contains(part).rect();
    rect.min + eframe::egui::Vec2::new(90.0, 8.0 + 14.0 * row as f32)
}

fn press_secondary(harness: &mut TestHarness, pos: eframe::egui::Pos2) {
    harness.hover_at(pos);
    harness.run();
    for pressed in [true, false] {
        harness.event(Event::PointerButton {
            pos,
            button: eframe::egui::PointerButton::Secondary,
            pressed,
            modifiers: Modifiers::NONE,
        });
        harness.step();
    }
    harness.run();
}

fn copied(harness: &TestHarness) -> Option<String> {
    let commands = &harness.output().platform_output.commands;
    commands.iter().find_map(|command| match command {
        eframe::egui::OutputCommand::CopyText(text) => Some(text.clone()),
        _ => None,
    })
}

const ORDERS: &str =
    r#"{"orders":[{"id":123456789012345678901,"note":null},{"id":7,"note":"ab"}]}"#;

#[test]
fn a_value_of_the_response_becomes_a_variable() {
    let (runtime, server) = server(ResponseTemplate::new(200).set_body_string(ORDERS));
    let mut harness = harness();
    create_collection(&mut harness, "Api");
    create_request(&mut harness, "Api", "Orders");
    request(&mut harness).url = format!("{}/orders", server.uri());
    click(&mut harness, "Send");
    wait_for(&mut harness, "200 OK");
    harness.run();

    // Row 0 is "{", row 3 has the first id.
    let pos = point_in_body(&harness, "\"orders\"", 3);
    press_secondary(&mut harness, pos);
    harness.get_by_label("$.orders[0].id");
    click(&mut harness, "Use as variable…");
    harness.get_by_label_contains("stays on this computer");
    fill(&mut harness, "Name", "order");
    click(&mut harness, "Add rule");
    harness.get_by_label("✔ order");
    assert_eq!(
        request(&mut harness).captures,
        [Capture {
            variable: "order".into(),
            source: CaptureSource::Body("$.orders[0].id".into()),
            enabled: true,
        }]
    );
    assert_eq!(count_received(&runtime, &server, "/orders"), 1);

    // The same name replaces the rule, but says so.
    let pos = point_in_body(&harness, "\"orders\"", 4);
    press_secondary(&mut harness, pos);
    harness.get_by_label("$.orders[0].note");
    assert!(
        harness
            .get_by_label("Use as variable…")
            .accesskit_node()
            .is_disabled()
    );
    harness.key_press(Key::Escape);
    harness.run();
    let below = point_in_body(&harness, "\"orders\"", 7);
    press_secondary(&mut harness, below);
    harness.get_by_label("$.orders[1].id");
    click(&mut harness, "Use as variable…");
    fill(&mut harness, "Name", "order");
    harness.get_by_label("Replaces the rule that takes $.orders[0].id");
    click(&mut harness, "Cancel");
    assert_eq!(request(&mut harness).captures.len(), 1);

    // After a change of the request, the response does not belong to it any more.
    request(&mut harness).method = "POST".into();
    press_secondary(&mut harness, below);
    click(&mut harness, "Use as variable…");
    click(&mut harness, "Add rule");
    wait_for(&mut harness, "The rule is added");
    assert!(harness.query_by_label("✔ id").is_none());

    shortcut(&mut harness, Key::S);
    click(&mut harness, "New tab");
    request(&mut harness).url = format!("{}/{{{{order}}}}", server.uri());
    click(&mut harness, "Send");
    wait_for(&mut harness, "200 OK");
    assert_eq!(
        count_received(&runtime, &server, "/123456789012345678901"),
        1
    );
    assert_eq!(files_with(&harness, "123456789012345678901"), [""; 0]);
}

#[test]
fn a_filter_shows_a_part_of_the_response() {
    let (_runtime, server) = server(ResponseTemplate::new(200).set_body_string(ORDERS));
    let mut harness = harness();
    request(&mut harness).url = server.uri();
    click(&mut harness, "Send");
    wait_for(&mut harness, "200 OK");
    harness.run();
    click(&mut harness, "Filter");
    fill(&mut harness, "Filter with a JSONPath", "$.orders[*].id");
    wait_for(&mut harness, "2 matches");
    harness.get_by_label("[\n  123456789012345678901,\n  7\n]");
    harness.get_by_label("Copy").click();
    harness.step();
    assert_eq!(
        copied(&harness).unwrap(),
        "[\n  123456789012345678901,\n  7\n]"
    );

    // The keyboard is enough: a search finds the value, and a button has the menu.
    shortcut(&mut harness, Key::F);
    fill(&mut harness, "Find in the response", "7\n");
    harness.run();
    click(&mut harness, "Close search");
    fill(&mut harness, "Filter with a JSONPath", "orders[1]");
    wait_for(&mut harness, "1 match");
    shortcut(&mut harness, Key::F);
    fill(&mut harness, "Find in the response", "ab");
    click(&mut harness, "Value ⏷");
    harness.get_by_label("$.orders[1].note");
    harness.get_by_label("Copy value").click();
    harness.step();
    assert_eq!(copied(&harness).unwrap(), "ab");
    harness.run();

    fill(&mut harness, "Filter with a JSONPath", "$.orders[");
    harness.get_by_label_contains("$.orders[: ");
    fill(&mut harness, "Filter with a JSONPath", "$.nope");
    wait_for(&mut harness, "Nothing matches this path");
    click(&mut harness, "Close filter");
    harness.get_by_label_contains("\"orders\": [");

    click(&mut harness, "Raw");
    assert!(harness.query_by_label("Filter").is_none());
}

#[test]
fn parts_of_a_response_can_be_folded() {
    let (_runtime, server) = server(ResponseTemplate::new(200).set_body_string(ORDERS));
    let mut harness = harness();
    request(&mut harness).url = server.uri();
    click(&mut harness, "Send");
    wait_for(&mut harness, "200 OK");
    harness.run();
    click(&mut harness, "Fold ⏷");
    click(&mut harness, "Fold all");
    harness.get_by_label("{\n  \"orders\": [ … ] 2 items\n}");

    // The value is still the one that was clicked.
    let pos = point_in_body(&harness, "\"orders\"", 1);
    press_secondary(&mut harness, pos + eframe::egui::Vec2::new(110.0, 0.0));
    harness.get_by_label("$.orders");
    harness.key_press(Key::Escape);
    harness.run();
    harness.get_by_label("Copy").click();
    harness.step();
    assert!(copied(&harness).unwrap().contains("123456789012345678901"));
    harness.run();

    shortcut(&mut harness, Key::F);
    fill(&mut harness, "Find in the response", "ab");
    harness.run();
    harness.get_by_label_contains(
        "    { … } 2 items\n    {\n      \"id\": 7,\n      \"note\": \"ab\"",
    );
    click(&mut harness, "Close search");
    click(&mut harness, "Fold ⏷");
    click(&mut harness, "Unfold all");
    harness.get_by_label_contains("\"id\": 123456789012345678901");

    click(&mut harness, "Filter");
    fill(&mut harness, "Filter with a JSONPath", "$.orders[0]");
    wait_for(&mut harness, "1 match");
    click(&mut harness, "Fold line 1");
    harness.get_by_label("{ … } 2 items");
    click(&mut harness, "Close filter");

    click(&mut harness, "Raw");
    assert!(harness.query_by_label("Fold ⏷").is_none());
    assert!(harness.query_by_label_contains("Fold line").is_none());
}

#[test]
fn the_buttons_of_a_response_never_overlap() {
    let (_runtime, server) = server(ResponseTemplate::new(200).set_body_string(ORDERS));
    for (width, height) in [(720.0, 420.0), (1000.0, 760.0), (1200.0, 760.0)] {
        let mut harness = harness();
        harness.set_size(eframe::egui::Vec2::new(width, height));
        harness.run();
        request(&mut harness).url = server.uri();
        click(&mut harness, "Send");
        wait_for(&mut harness, "200 OK");
        harness.run();
        let names = ["Request", "Fold ⏷", "Value ⏷", "Filter", "Pretty", "Raw"];
        let buttons = names.map(|name| harness.get_by_label(name).rect());
        let body = harness.get_by_label_contains("\"orders\"").rect();
        for (index, button) in buttons.iter().enumerate() {
            let mut others = buttons[index + 1..].iter().chain([&body]);
            assert!(
                !others.any(|other| other.intersects(*button)),
                "{width}: {buttons:?}"
            );
        }
    }
}

#[test]
fn a_yaml_response_can_be_folded() {
    let body = "servers:\n- host: a.io\n  port: 80\nnotes: |\n  one\n\n  two\n";
    let answer = ResponseTemplate::new(200).set_body_raw(body, "application/yaml");
    let (_runtime, server) = server(answer);
    let mut harness = harness();
    request(&mut harness).url = server.uri();
    click(&mut harness, "Send");
    wait_for(&mut harness, "200 OK");
    harness.run();
    assert!(harness.query_by_label("Filter").is_none());
    click(&mut harness, "Fold line 4");
    harness.get_by_label("servers:\n- host: a.io\n  port: 80\nnotes: | … 3 lines\n");
    click(&mut harness, "Fold ⏷");
    click(&mut harness, "Fold all");
    harness.get_by_label("servers: … 1 item\nnotes: | … 3 lines\n");
}

#[test]
fn headers_are_readable() {
    let long_name = format!("x-{}", "long-name-".repeat(12));
    let sources = ["https://images.example.com"; 12].join(" ");
    let cookie = format!("session={}", "abcdef ".repeat(30).trim());
    let response = ResponseTemplate::new(200)
        .insert_header("access-control-expose-headers", "same-site")
        .insert_header("content-security-policy", sources.as_str())
        .insert_header("set-cookie", cookie.as_str())
        .insert_header(long_name.as_str(), "value-of-long")
        .insert_header("x-last", "end");
    let (_runtime, server) = server(response);
    let mut harness = harness();
    harness.set_size(eframe::egui::Vec2::new(1200.0, 760.0));
    harness.run();
    request(&mut harness).url = server.uri();
    click(&mut harness, "Send");
    wait_for(&mut harness, "200 OK");
    harness.get_by_label_contains("Headers ").click();
    harness.run();
    for shown_cookie in ["••••••••", &cookie] {
        let mut rows = [
            ("access-control-expose-headers", "same-site"),
            ("content-security-policy", &sources),
            ("set-cookie", shown_cookie),
            (&long_name, "value-of-long"),
            ("x-last", "end"),
        ]
        .map(|(name, value)| [name, value].map(|text| harness.get_by_label(text).rect()));
        let is_one_line = |rect: eframe::egui::Rect| rect.height() < 20.0;
        assert!(
            is_one_line(rows[0][0]) && is_one_line(rows[1][0]),
            "{rows:?}"
        );
        // The rest wraps, so that everything stays in the window.
        assert!(
            !is_one_line(rows[1][1]) && !is_one_line(rows[3][0]),
            "{rows:?}"
        );
        for [name, value] in rows {
            assert!(
                name.right() < value.left() && value.right() < 1200.0,
                "{name:?} {value:?}"
            );
            let difference = name.top() - value.top();
            assert!(difference.abs() < 3.0, "{name:?} {value:?}");
        }
        rows.sort_by(|a, b| a[0].top().total_cmp(&b[0].top()));
        for pair in rows.windows(2) {
            let end = pair[0][0].bottom().max(pair[0][1].bottom());
            let next = pair[1][0].top().min(pair[1][1].top());
            assert!(end <= next, "rows overlap: {pair:?}");
        }
        if shown_cookie != cookie {
            click(&mut harness, "Show set-cookie");
        }
    }
}

#[test]
fn the_response_fits_into_every_window() {
    let (_runtime, server) = server(ResponseTemplate::new(200).set_body_string("the body"));
    for (width, height) in [
        (720.0, 420.0),
        (720.0, 800.0),
        (1000.0, 760.0),
        (1200.0, 760.0),
    ] {
        let mut harness = harness();
        harness.set_size(eframe::egui::Vec2::new(width, height));
        harness.run();
        request(&mut harness).url = server.uri();
        click(&mut harness, "Send");
        wait_for(&mut harness, "200 OK");
        harness.run();
        let body = harness.get_by_label("the body").rect();
        assert!(body.height() > height * 0.2, "{width}x{height}: {body:?}");
        // The smallest window with the largest text.
        harness.set_size(eframe::egui::Vec2::new(240.0, 140.0));
        harness.run();
    }
}

#[test]
fn only_json_has_a_filter() {
    let (_runtime, server) = server(ResponseTemplate::new(200).set_body_string("plain text"));
    let mut harness = harness();
    request(&mut harness).url = server.uri();
    click(&mut harness, "Send");
    wait_for(&mut harness, "plain text");
    assert!(harness.query_by_label("Filter").is_none());
    assert!(harness.query_by_label("Value ⏷").is_none());
}

#[test]
fn a_large_number_from_a_response_stays_exact() {
    let body = r#"{"id":123456789012345678901}"#;
    let (runtime, server) = server(ResponseTemplate::new(200).set_body_string(body));
    let mut harness = harness();
    create_collection(&mut harness, "Api");
    create_request(&mut harness, "Api", "Create");
    request(&mut harness).url = server.uri();
    request(&mut harness).captures = vec![Capture {
        variable: "id".into(),
        source: CaptureSource::Body("id".into()),
        enabled: true,
    }];
    click(&mut harness, "Send");
    wait_for(&mut harness, "✔ id");

    click(&mut harness, "New tab");
    request(&mut harness).url = format!("{}/{{{{id}}}}", server.uri());
    click(&mut harness, "Send");
    wait_for(&mut harness, "200 OK");
    let received = runtime.block_on(server.received_requests()).unwrap();
    assert_eq!(received[1].url.path(), "/123456789012345678901");
}

#[test]
fn a_captured_token_is_not_written_to_the_request() {
    let body = r#"{"token":"abc123","typed":"new"}"#;
    let (_runtime, server) = server(ResponseTemplate::new(200).set_body_string(body));
    let mut harness = harness();
    create_collection(&mut harness, "Api");
    create_request(&mut harness, "Api", "Login");
    let login = request(&mut harness);
    login.url = server.uri();
    login.variables = vec![Variable::new("token", ""), Variable::new("typed", "mine")];
    login.captures = ["token", "typed"]
        .map(|name| Capture {
            variable: name.into(),
            source: CaptureSource::Body(name.into()),
            enabled: true,
        })
        .into();
    harness.run();
    shortcut(&mut harness, Key::S);
    click(&mut harness, "Send");
    wait_for(&mut harness, "✔ token");
    assert_eq!(request(&mut harness).variables[0].value, "abc123");
    harness.run();
    assert!(
        harness
            .query_by_label("Save request")
            .is_some_and(|save| save.accesskit_node().is_disabled())
    );

    request(&mut harness).method = "POST".into();
    harness.run();
    shortcut(&mut harness, Key::S);
    let on_disk = |harness: &TestHarness| {
        let store = collection(harness, "api");
        store
            .request(Path::new("login.json"))
            .unwrap()
            .value
            .clone()
    };
    let saved = on_disk(&harness);
    assert_eq!(saved.method, "POST");
    assert_eq!(saved.variables[0].value, "");
    assert_eq!(saved.variables[1].value, "mine");

    let mut harness = restart(harness);
    assert_eq!(request(&mut harness).variables[0].value, "abc123");
    request(&mut harness).variables[0].value = "typed by hand".into();
    harness.run();
    shortcut(&mut harness, Key::S);
    let saved = on_disk(&harness);
    assert_eq!(saved.variables[0].value, "typed by hand");
    assert_eq!(saved.variables[1].value, "mine");
}

#[test]
fn cookies_are_listed_and_deleted() {
    let response = ResponseTemplate::new(200).insert_header("set-cookie", "sid=abc; Path=/");
    let (runtime, server) = server(response);
    let mut harness = harness();
    create_collection(&mut harness, "Api");
    create_request(&mut harness, "Api", "Login");
    request(&mut harness).url = server.uri();
    for _ in 0..2 {
        click(&mut harness, "Send");
        wait_for(&mut harness, "200 OK");
    }
    let received = runtime.block_on(server.received_requests()).unwrap();
    assert!(!received[0].headers.contains_key("cookie"));
    assert_eq!(received[1].headers["cookie"], "sid=abc");

    harness.get_by_label("Api").click_secondary();
    harness.run();
    click(&mut harness, "Cookies…");
    assert!(harness.query_by_label("abc").is_none());
    click(&mut harness, "Show sid of 127.0.0.1");
    harness.get_by_label("abc");
    click(&mut harness, "Delete all");
    harness.get_by_label("No cookies yet");
}

#[test]
fn secrets_are_hidden_until_a_click() {
    let response = ResponseTemplate::new(200)
        .insert_header("set-cookie", "sid=hush-cookie")
        .insert_header("x-plain", "visible")
        .set_body_string("{\"token\":\"hush-captured\"}");
    let (_runtime, server) = server(response);
    let mut harness = harness();
    create_collection(&mut harness, "Api");
    create_request(&mut harness, "Api", "Login");
    let url = server.uri();
    let sent = request(&mut harness);
    sent.url = format!("{url}/{{{{token}}}}");
    sent.variables = vec![Variable {
        secret: true,
        ..Variable::new("token", "hush-token")
    }];
    sent.auth = Auth::ApiKey {
        name: "key".into(),
        value: "hush-typed".into(),
        placement: ApiKeyPlacement::Query,
    };
    sent.captures = vec![Capture {
        variable: "session".into(),
        source: CaptureSource::Body("$.token".into()),
        enabled: true,
    }];
    harness.run();
    harness.get_by_label(&format!("{url}/•••?key=•••"));

    click(&mut harness, "Send");
    wait_for(&mut harness, "200 OK");
    // The request has no headers, so only this button has a number.
    let headers = |node: &AccessKitNode| {
        node.label()
            .is_some_and(|label| label.starts_with("Headers "))
    };
    harness.get(By::new().predicate(headers)).click();
    harness.run();
    harness.get_by_label("visible");
    let shown =
        |harness: &TestHarness, text: &str| harness.query_all_by_label_contains(text).count();
    assert_eq!(shown(&harness, "hush-cookie"), 0);
    assert_eq!(shown(&harness, "hush-typed"), 0);
    click(&mut harness, "Show set-cookie");
    assert_eq!(shown(&harness, "hush-cookie"), 1);
    click(&mut harness, "Show the whole address");
    assert_eq!(shown(&harness, "hush-typed"), 1);

    choose(&mut harness, "Api", "Settings…");
    harness.get_by_label("Taken from responses");
    assert_eq!(shown(&harness, "hush-captured"), 0);
    click(&mut harness, "Show session");
    assert_eq!(shown(&harness, "hush-captured"), 1);
}

/// The clipboard is only known in the frame of the click.
fn copy_with(harness: &mut TestHarness, label: &str) -> String {
    harness.get_by_label(label).click();
    let mut frames = (0..5).map(|_| {
        harness.step();
        copied(harness)
    });
    let text = frames.find_map(|text| text).expect("nothing was copied");
    harness.run();
    text
}

fn is_shown(harness: &TestHarness, text: &str) -> bool {
    harness.query_all_by_label_contains(text).count() > 0
}

#[test]
fn the_sent_request_is_shown_and_hides_its_secrets_with_every_send() {
    let response = ResponseTemplate::new(200).insert_header("set-cookie", "sid=hush-cookie");
    let (runtime, server) = server(response);
    let mut harness = harness();
    create_collection(&mut harness, "Api");
    create_request(&mut harness, "Api", "Orders");
    let sent = request(&mut harness);
    sent.url = format!("{}/{{{{token}}}}", server.uri());
    sent.method = "POST".into();
    sent.variables = vec![Variable {
        secret: true,
        ..Variable::new("token", "hush-token")
    }];
    sent.auth = Auth::Bearer {
        token: "hush-bearer".into(),
    };
    sent.headers = vec![KeyValue::new("X-Id", "{{$uuid}}")];
    harness.run();
    let mut count = 0;
    let mut send_and_open = |harness: &mut TestHarness| {
        click(harness, "Send");
        wait_for(harness, "200 OK");
        count += 1;
        let start = Instant::now();
        while runtime.block_on(server.received_requests()).unwrap().len() < count {
            assert!(start.elapsed() < Duration::from_secs(15));
        }
        click_when_shown(harness, "Request");
    };
    let secrets = ["hush-token", "hush-bearer"];

    send_and_open(&mut harness);
    // One is the preview of the address in the editor.
    let address = format!("{}/•••", server.uri());
    assert_eq!(harness.query_all_by_label(&address).count(), 2);
    harness.get_by_label("Bearer •••");
    harness.get_by_label("token · request");
    harness.get_by_label("user-agent");
    assert!(secrets.iter().all(|secret| !is_shown(&harness, secret)));
    let received = runtime.block_on(server.received_requests()).unwrap();
    let id = received[0].headers["x-id"].to_str().unwrap().to_owned();
    harness.get_by_label(&id);
    assert_eq!(copy_with(&mut harness, "Bearer •••"), "Bearer •••");

    click(&mut harness, "Show secrets");
    harness.get_by_label("Secrets are visible");
    assert!(secrets.iter().all(|secret| is_shown(&harness, secret)));
    click(&mut harness, "Hide secrets");
    assert!(secrets.iter().all(|secret| !is_shown(&harness, secret)));
    click(&mut harness, "Show secrets");

    send_and_open(&mut harness);
    harness.get_by_label("cookie");
    assert!(!is_shown(&harness, "hush"));
    click(&mut harness, "Show secrets");
    assert!(is_shown(&harness, "sid=hush-cookie"));

    let harness = restart(harness);
    assert!(!is_shown(&harness, "Show secrets"));
    assert_eq!(files_with(&harness, "hush"), Vec::<String>::new());
}

/// `/login` leads to `/home` on another host name, `/lost` to a server that is not there.
fn redirecting_server() -> (tokio::runtime::Runtime, MockServer) {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let nowhere = format!("http://{}/gone", listener.local_addr().unwrap());
    drop(listener);
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let server = runtime.block_on(async {
        let server = MockServer::start().await;
        let home = format!(
            "http://localhost:{}/home?code=hush-code",
            server.address().port()
        );
        let answer = move |request: &wiremock::Request| {
            let to = |address: &str| ResponseTemplate::new(302).insert_header("location", address);
            match request.url.path() {
                "/login" => to(&home),
                "/lost" => to(&nowhere),
                _ => ResponseTemplate::new(200),
            }
        };
        let mock = Mock::given(any()).respond_with(answer);
        mock.mount(&server).await;
        server
    });
    (runtime, server)
}

#[test]
fn every_redirect_is_a_step_that_shows_what_changed() {
    let (_runtime, server) = redirecting_server();
    let mut harness = harness();
    let sent = request(&mut harness);
    sent.url = format!("{}/login", server.uri());
    sent.method = "POST".into();
    sent.auth = Auth::Bearer {
        token: "hush-token".into(),
    };
    sent.body = Body::Json { text: "{}".into() };
    harness.run();
    click(&mut harness, "Send");
    wait_for(&mut harness, "200 OK");
    click(&mut harness, "Request");

    // The last step is open, because the response belongs to it.
    harness.get_by_label("1 POST /login · 302");
    harness.get_by_label("2 GET /home · 200");
    harness.get_by_label("Not sent to another server");
    harness.get_by_label("Belongs to the body");
    harness.get_by_label("Not sent again");
    let home = format!("http://localhost:{}/home?", server.address().port());
    harness.get_by_label(&format!("{home}•••"));
    assert!(!is_shown(&harness, "hush"));
    // The address, two headers and the body.
    assert_eq!(harness.query_all_by_label("−").count(), 4);
    assert_eq!(harness.query_all_by_label("+").count(), 1);
    click(&mut harness, "Show secrets");
    harness.get_by_label(&format!("{home}code=hush-code"));
    harness.get_by_label("Bearer hush-token");

    click(&mut harness, "1 POST /login · 302");
    harness.get_by_label("Bearer hush-token");
    harness.get_by_label("Copy the sent body");
    assert!(!is_shown(&harness, "Not sent"));
    assert_eq!(harness.query_all_by_label("−").count(), 0);

    click(&mut harness, "Send");
    wait_for(&mut harness, "200 OK");
    click(&mut harness, "Request");
    harness.get_by_label("Not sent again");
    assert!(!is_shown(&harness, "hush"));

    request(&mut harness).url = format!("{}/lost", server.uri());
    harness.run();
    click(&mut harness, "Send");
    wait_for(&mut harness, "Could not connect");
    click(&mut harness, "Request");
    harness.get_by_label("2 GET /gone");
    harness.get_by_label("The server may not have received this");
    click(&mut harness, "1 POST /lost · 302");
    assert!(!is_shown(&harness, "The server may not"));

    // Without a redirect, there are no steps.
    request(&mut harness).url = format!("{}/home", server.uri());
    harness.run();
    click(&mut harness, "Send");
    wait_for(&mut harness, "200 OK");
    click(&mut harness, "Request");
    assert!(harness.query_by_label("Steps").is_none());
}

#[test]
fn secrets_go_to_another_server_only_if_the_request_allows_it() {
    let (runtime, server) = redirecting_server();
    let mut harness = harness();
    create_collection(&mut harness, "Api");
    create_request(&mut harness, "Api", "Orders");
    let sent = request(&mut harness);
    sent.url = format!("{}/login", server.uri());
    sent.variables = vec![Variable {
        secret: true,
        ..Variable::new("id", "hush-id")
    }];
    sent.headers = vec![
        KeyValue::new("X-Id", "{{id}}"),
        KeyValue::new("X-Plain", "1"),
    ];
    harness.run();
    let sends_id = |harness: &mut TestHarness| {
        click(harness, "Send");
        wait_for(harness, "200 OK");
        click_when_shown(harness, "Request");
        let received = runtime.block_on(server.received_requests()).unwrap();
        let last = received.last().unwrap();
        assert_eq!(last.url.path(), "/home");
        assert!(last.headers.contains_key("x-plain"));
        last.headers.contains_key("x-id")
    };
    assert!(!sends_id(&mut harness));
    harness.get_by_label("Not sent to another server");

    let warning = "Every server that a redirect leads to can read the secrets of this request.";
    click(&mut harness, "Options");
    assert!(!is_shown(&harness, warning));
    click(&mut harness, "Send secrets to other servers");
    harness.get_by_label(warning);
    assert!(sends_id(&mut harness));
    assert!(!is_shown(&harness, "Not sent to another server"));
    assert!(!is_shown(&harness, "hush"));

    click(&mut harness, "Follow redirects");
    assert!(!is_shown(&harness, "Send secrets to other servers"));
}

#[test]
fn a_failed_request_can_be_checked() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    drop(listener);
    let mut harness = harness();
    let sent = request(&mut harness);
    sent.url.clone_from(&url);
    sent.auth = Auth::Basic {
        username: "me".into(),
        password: "hush ".into(),
    };
    harness.run();
    click(&mut harness, "Send");
    wait_for(&mut harness, "Could not connect");
    click(&mut harness, "Request");
    harness.get_by_label("The server may not have received this");
    harness.get_by_label("Basic •••");
    harness.get_by_label("User name: me");
    harness.get_by_label_contains("The password starts or ends with a space");
    click(&mut harness, "Error");
    harness.get_by_label_contains("Could not connect");

    request(&mut harness).body = Body::File {
        path: "/does/not/exist".into(),
        content_type: String::new(),
    };
    harness.run();
    click(&mut harness, "Send");
    wait_for(&mut harness, "Could not read");
    click(&mut harness, "Request");
    harness.get_by_label("Not sent");
    harness.get_by_label("/does/not/exist");

    // Nothing is known about a request that could not be prepared.
    request(&mut harness).url.clear();
    harness.run();
    click(&mut harness, "Send");
    wait_for(&mut harness, "The URL is empty");
    assert!(harness.query_by_label("Request").is_none());
}

#[test]
fn a_request_without_a_token_is_not_called_sent() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let token_url = format!("http://{}/token", listener.local_addr().unwrap());
    drop(listener);
    let mut harness = harness();
    let request = request(&mut harness);
    request.url = "http://127.0.0.1:1/".into();
    request.auth = Auth::OAuth2(Box::new(OAuth2 {
        grant: Grant::ClientCredentials,
        token_url,
        client_id: "me".into(),
        client_secret: "hush-client".into(),
        ..OAuth2::default()
    }));
    harness.run();
    click(&mut harness, "Send");
    wait_for(&mut harness, "Error");
    click_when_shown(&mut harness, "Error");
    harness.get_by_label("Request").click();
    harness.run();
    harness.get_by_label("Not sent");
    assert!(!is_shown(&harness, "hush-client"));
}

#[test]
fn the_sent_body_is_shown_in_every_window_size() {
    let (_runtime, server) = server(ResponseTemplate::new(200));
    let mut harness = harness();
    let sent = request(&mut harness);
    sent.url = server.uri();
    sent.method = "POST".into();
    sent.body = Body::Json {
        text: format!("{{\"password\":\"hush\",\"a\":\"{}\"}}", "x\n".repeat(200)),
    };
    harness.run();
    click(&mut harness, "Send");
    // A string cannot have a line break.
    click(&mut harness, "Send anyway");
    wait_for(&mut harness, "200 OK");
    click(&mut harness, "Request");
    let text = copy_with(&mut harness, "Copy the sent body");
    assert!(
        text.starts_with("{\"password\":\"•••\",\"a\":\"x"),
        "{text}"
    );
    click(&mut harness, "Show secrets");
    assert!(copy_with(&mut harness, "Copy the sent body").contains("hush"));
    for size in [[900.0, 700.0], [700.0, 420.0], [1600.0, 1000.0]] {
        harness.set_size(size.into());
        harness.run();
    }
}

#[test]
fn sent_requests_are_in_the_history() {
    let (_runtime, server) = server(ResponseTemplate::new(200).set_body_string("first"));
    let mut harness = harness();
    create_collection(&mut harness, "Api");
    create_request(&mut harness, "Api", "Users");
    request(&mut harness).variables = vec![Variable::new("host", server.uri())];
    request(&mut harness).url = "{{host}}/users".into();
    click(&mut harness, "Send");
    wait_for(&mut harness, "200 OK");
    request(&mut harness).url = "http://127.0.0.1:1/".into();
    click(&mut harness, "Send");
    wait_for(&mut harness, "Could not connect");

    choose(&mut harness, "Api", "History…");
    harness.get_by_label("GET http://127.0.0.1:1/");
    fill(&mut harness, "Filter history", "users 200");
    assert!(harness.query_by_label("GET http://127.0.0.1:1/").is_none());
    click(&mut harness, "GET {{host}}/users");
    assert_eq!(request(&mut harness).url, "{{host}}/users");
    harness.get_by_label_contains("From the history, sent at ");
    harness.get_by_label("200 OK");
    // The values of its secrets are not kept, so it cannot be shown as it was sent.
    assert!(harness.query_by_label("Request").is_none());

    choose(&mut harness, "Api", "History…");
    click(&mut harness, "Clear history");
    harness.get_by_label("Requests that you send appear here");
}

fn open_shared_history(harness: &mut TestHarness) {
    click(harness, "Preferences");
    click(harness, "History of unsaved requests…");
}

/// Sends the open request to an address and waits for the answer.
fn send_to(harness: &mut TestHarness, url: &str) {
    request(harness).url = url.into();
    harness.run();
    harness.get_by_label("Send").click();
    harness.run_ok();
    wait_for(harness, "200 OK");
}

fn shows_entry(harness: &TestHarness, url: &str) -> bool {
    harness.query_by_label(&format!("GET {url}")).is_some()
}

#[test]
fn requests_outside_of_a_collection_have_a_history() {
    let (_runtime, server) = server(ResponseTemplate::new(200).set_body_string("first"));
    let loose = format!("{}/loose", server.uri());
    let saved = format!("{}/saved", server.uri());
    let mut harness = harness();
    send_to(&mut harness, &loose);
    assert!(harness.query_by_label("History of this request").is_none());
    open_shared_history(&mut harness);
    harness.get_by_label("History of unsaved requests");
    assert!(shows_entry(&harness, &loose));
    click(&mut harness, "Close");

    create_collection(&mut harness, "Api");
    create_request(&mut harness, "Api", "Users");
    send_to(&mut harness, &saved);
    choose(&mut harness, "Api", "History…");
    harness.get_by_label("History of \"Api\"");
    assert!(shows_entry(&harness, &saved) && !shows_entry(&harness, &loose));
    click(&mut harness, "Close");
    open_shared_history(&mut harness);
    assert!(!shows_entry(&harness, &saved));

    click(&mut harness, &format!("GET {loose}"));
    assert_eq!(request(&mut harness).url, loose);
    harness.get_by_label_contains("From the history, sent at ");
    // There is no request that it was sent from.
    assert!(harness.query_by_label("Open original").is_none());
    // The menu of the environments is only there for tabs with a collection.
    assert!(harness.query_by_label("Environment").is_none());

    open_shared_history(&mut harness);
    click(&mut harness, "Clear history");
    harness.get_by_label("Requests that you send appear here");
    click(&mut harness, "Close");
    choose(&mut harness, "Api", "History…");
    assert!(shows_entry(&harness, &saved));
}

#[test]
fn a_request_has_its_own_history() {
    let (_runtime, server) = server(ResponseTemplate::new(200));
    let url = format!("{}/same", server.uri());
    let mut harness = harness();
    create_collection(&mut harness, "Api");
    choose(&mut harness, "Api", "New folder…");
    fill(&mut harness, "Name", "Admin");
    click(&mut harness, "Create");
    harness.get_by_label("Admin").click_secondary();
    harness.run();
    assert!(harness.query_by_label("History…").is_none());
    harness.key_press(Key::Escape);
    harness.run();
    for name in ["One", "Two"] {
        create_request(&mut harness, "Admin", name);
        click(&mut harness, "History of this request");
        harness.get_by_label_contains("Nothing yet.");
        click(&mut harness, "Close");
        request(&mut harness).variables = vec![Variable {
            secret: true,
            ..Variable::new("token", "hush-own")
        }];
        send_to(&mut harness, &url);
        shortcut(&mut harness, Key::S);
    }
    let entries = |harness: &TestHarness| harness.query_all_by_label(&format!("GET {url}")).count();
    choose(&mut harness, "Api", "History…");
    assert_eq!(entries(&harness), 2);
    click(&mut harness, "Close");
    click(&mut harness, "History of this request");
    harness.get_by_label("History of \"Two\"");
    assert_eq!(entries(&harness), 1);
    assert!(harness.query_by_label("Clear history").is_none());
    click(&mut harness, "Close");

    for (old, new) in [("One", "First"), ("Admin", "Staff")] {
        choose(&mut harness, old, "Rename…");
        fill(&mut harness, "Name", new);
        harness.key_press(Key::Enter);
        harness.run();
    }
    choose(&mut harness, "First", "History…");
    assert_eq!(entries(&harness), 1);
    click(&mut harness, "Close");
    choose(&mut harness, "First", "Duplicate");
    choose(&mut harness, "First copy", "History…");
    assert_eq!(entries(&harness), 0);
    click(&mut harness, "Close");

    choose(&mut harness, "First", "Delete");
    create_request(&mut harness, "Staff", "First");
    choose(&mut harness, "First", "History…");
    harness.get_by_label_contains("Nothing yet.");
    click(&mut harness, "Close");
    choose(&mut harness, "Api", "History…");
    assert_eq!(entries(&harness), 2);
    click(&mut harness, "Close");

    // The same if the file was deleted by another program.
    let file = collection(&harness, "api")
        .root()
        .join("requests/staff/two.json");
    std::fs::remove_file(file).unwrap();
    focus_window(&mut harness);
    create_request(&mut harness, "Staff", "Two");
    choose(&mut harness, "Two", "History…");
    harness.get_by_label_contains("Nothing yet.");

    for text in ["/same", "staff", "two.json"] {
        assert_eq!(local_files_with(&harness, text), [""; 0], "{text}");
    }
    assert_eq!(files_with(&harness, "hush"), [""; 0]);
}

const COPY: &str = "Changes here do not affect the original request.";

fn has(harness: &TestHarness, text: &str) -> bool {
    harness.query_all_by_label_contains(text).next().is_some()
}

fn url_on_disk(harness: &TestHarness, path: &str) -> String {
    let store = collection(harness, "api");
    store.request(path.as_ref()).unwrap().value.url.clone()
}

/// A collection with the request "Users", which was sent once and changed since.
/// Returns the address that was sent.
fn harness_with_history() -> (TestHarness, String) {
    let sent = "http://127.0.0.1:1/sent".to_owned();
    let mut harness = harness();
    create_collection(&mut harness, "Api");
    create_request(&mut harness, "Api", "Users");
    request(&mut harness).url.clone_from(&sent);
    click(&mut harness, "Send");
    wait_for(&mut harness, "Could not connect");
    harness.run();
    request(&mut harness).url = "https://now".into();
    shortcut(&mut harness, Key::S);
    (harness, sent)
}

fn open_from_history(harness: &mut TestHarness, url: &str) {
    choose(harness, "Api", "History…");
    click(harness, &format!("GET {url}"));
}

#[test]
fn a_request_from_the_history_is_marked_as_a_copy() {
    let (mut harness, sent) = harness_with_history();
    assert!(!has(&harness, COPY));
    open_from_history(&mut harness, &sent);
    assert_eq!(request(&mut harness).url, sent);
    // The request failed, so the response has no time.
    harness.get_by_label_contains(COPY);
    harness.get_by_label("Tab Users, from the history");
    harness.get_by_label("Tab Users");

    // The same entry is not opened twice, and other requests do not replace it.
    click(&mut harness, "Tab Users");
    open_from_history(&mut harness, &sent);
    assert_eq!(request(&mut harness).url, sent);
    create_request(&mut harness, "Api", "Other");
    let tab = "Tab Users, from the history";
    assert_eq!(harness.query_all_by_label(tab).count(), 1);

    let mut harness = restart(harness);
    click(&mut harness, tab);
    harness.get_by_label_contains(COPY);
    assert!(!has(&harness, "Could not connect"));
    open_from_history(&mut harness, &sent);
    assert_eq!(harness.query_all_by_label(tab).count(), 1);
    harness.get_by_label_contains("Could not connect");
    assert_eq!(local_files_with(&harness, "users.json"), [""; 0]);

    // An unchanged copy closes without a question.
    shortcut(&mut harness, Key::W);
    assert!(harness.query_by_label(tab).is_none());
    assert!(!has(&harness, "changes that are not saved"));

    // An edited one asks, and the entry opens again as it was sent.
    open_from_history(&mut harness, &sent);
    request(&mut harness).url = "https://edited".into();
    harness.run();
    open_from_history(&mut harness, &sent);
    assert_eq!(request(&mut harness).url, sent);
    assert_eq!(harness.query_all_by_label(tab).count(), 2);
    request(&mut harness).url = "https://edited/2".into();
    shortcut(&mut harness, Key::W);
    harness.get_by_label_contains("changes that are not saved");
}

#[test]
fn a_copy_from_the_history_is_saved_as_a_new_request() {
    let (mut harness, sent) = harness_with_history();
    open_from_history(&mut harness, &sent);
    click(&mut harness, "Save as new request");
    click(&mut harness, "Save");
    assert!(!has(&harness, COPY));
    assert_eq!(names(&harness, "api"), ["Users", "Users"]);
    assert_eq!(url_on_disk(&harness, "users.json"), "https://now");
    assert_eq!(harness.query_all_by_label("Tab Users").count(), 2);
    harness.get_by_label("Save request");
}

#[test]
fn a_copy_leads_to_its_original() {
    let (mut harness, sent) = harness_with_history();
    open_from_history(&mut harness, &sent);
    choose(&mut harness, "Users", "Rename…");
    fill(&mut harness, "Name", "People");
    harness.key_press(Key::Enter);
    harness.run();
    click(&mut harness, "Open original");
    assert_eq!(request(&mut harness).url, "https://now");
    assert!(!has(&harness, COPY));
    harness.get_by_label("Tab People");

    // Its tab does not have to be open.
    shortcut(&mut harness, Key::W);
    let mut harness = restart(harness);
    click(&mut harness, "Open original");
    assert_eq!(request(&mut harness).url, "https://now");

    // A new request with the same path is another one.
    choose(&mut harness, "People", "Delete");
    create_request(&mut harness, "Api", "People");
    click(&mut harness, "Tab Users, from the history");
    harness.get_by_label_contains(COPY);
    assert!(harness.query_by_label("Open original").is_none());
}

#[test]
fn a_copy_says_that_its_secrets_are_missing() {
    let missing = "The values of its secrets are not kept";
    let (mut harness, sent) = harness_with_history();
    open_from_history(&mut harness, &sent);
    assert!(!has(&harness, missing));
    request(&mut harness).variables = vec![Variable {
        secret: true,
        ..Variable::new("token", "")
    }];
    harness.run();
    harness.get_by_label_contains(missing);
    request(&mut harness).variables[0].value = "hush".into();
    harness.run();
    assert!(!has(&harness, missing));
}

#[test]
fn the_buttons_of_a_copy_fit_into_narrow_windows() {
    let (mut harness, sent) = harness_with_history();
    let small = [600.0, 420.0];
    harness.set_size(small.into());
    harness.run();
    let usual = harness.get_by_label("URL").rect().width();
    harness.set_size([1400.0, 800.0].into());
    open_from_history(&mut harness, &sent);
    for size in [[1400.0, 800.0], [830.0, 600.0], small] {
        harness.set_size(size.into());
        harness.run();
        let screen = harness.ctx.content_rect();
        for label in [
            "URL",
            "Send",
            "Save as new request",
            "Code",
            "Open original",
        ] {
            let rect = harness.get_by_label(label).rect();
            assert!(screen.contains_rect(rect), "{label} {size:?} {rect:?}");
        }
        let url = harness.get_by_label("URL").rect();
        assert!(url.width() >= usual, "{size:?} {} {usual}", url.width());
    }
}

fn shift_shortcut(harness: &mut TestHarness, key: Key) {
    harness.key_press_modifiers(Modifiers::COMMAND | Modifiers::SHIFT, key);
    harness.run();
}

fn tabs(harness: &TestHarness) -> Vec<String> {
    let tabs = harness.query_all_by_label_contains("Tab ");
    let names = tabs.filter_map(|tab| tab.accesskit_node().label());
    names.filter(|name| name.starts_with("Tab ")).collect()
}

/// A collection with open requests.
fn harness_with_tabs(names: &[&str]) -> TestHarness {
    let mut harness = harness();
    create_collection(&mut harness, "Api");
    for name in names {
        create_request(&mut harness, "Api", name);
    }
    harness
}

fn edit(harness: &mut TestHarness, tab: &str, url: &str) {
    click(harness, tab);
    request(harness).url = url.into();
    harness.run();
}

#[test]
fn other_tabs_are_closed() {
    let mut harness = harness_with_tabs(&["One", "Two", "Three"]);
    choose(&mut harness, "Tab Two", "Close others");
    assert_eq!(tabs(&harness), ["Tab Two"]);
    assert_eq!(request(&mut harness).name, "Two");
    harness.get_by_label("Tab Two").click_secondary();
    harness.run();
    assert!(!is_enabled(&harness, "Close others"));
    click(&mut harness, "Close");
    assert!(harness.query_by_label("Tab Two").is_none());
}

#[test]
fn closing_other_tabs_asks_once_about_changes() {
    let mut harness = harness_with_tabs(&["One", "Two", "Three", "Four"]);
    for name in ["One", "Two", "Three"] {
        edit(&mut harness, &format!("Tab {name}"), "https://changed");
    }
    // The change of the tab that stays is not a part of the question.
    choose(&mut harness, "Tab One", "Close others");
    harness.get_by_label("2 requests have changes that are not saved.");
    assert!(harness.query_by_label("Cancel").is_none());
    click(&mut harness, "Keep them open");
    let left = ["Tab One", "Tab Two", "Tab Three"];
    assert_eq!(tabs(&harness), left);

    shift_shortcut(&mut harness, Key::W);
    harness.key_press(Key::Escape);
    harness.run();
    assert_eq!(tabs(&harness), left);
    click(&mut harness, "Tab Two");
    assert_eq!(request(&mut harness).url, "https://changed");

    shift_shortcut(&mut harness, Key::W);
    click(&mut harness, "Discard changes");
    assert_eq!(tabs(&harness), ["Tab Two"]);
    assert_eq!(request(&mut harness).url, "https://changed");
}

#[test]
fn all_requests_with_a_file_are_saved() {
    let mut harness = harness_with_tabs(&["One", "Two", "Three"]);
    shift_shortcut(&mut harness, Key::S);
    harness.get_by_label("There is nothing to save");

    edit(&mut harness, "Tab One", "https://one?a=1");
    edit(&mut harness, "Tab Two", "https://two");
    click(&mut harness, "Tab Three");
    shift_shortcut(&mut harness, Key::S);
    harness.get_by_label("Saved 2 requests");
    assert_eq!(request(&mut harness).name, "Three");
    assert_eq!(url_on_disk(&harness, "one.json"), "https://one");
    assert_eq!(url_on_disk(&harness, "two.json"), "https://two");

    // The other shortcut is still only for one.
    edit(&mut harness, "Tab One", "https://one/2");
    edit(&mut harness, "Tab Two", "https://two/2");
    shortcut(&mut harness, Key::S);
    assert_eq!(url_on_disk(&harness, "one.json"), "https://one");
    assert_eq!(url_on_disk(&harness, "two.json"), "https://two/2");
    choose(&mut harness, "Tab Three", "Save all");
    harness.get_by_label("Saved 1 request");
    assert_eq!(url_on_disk(&harness, "one.json"), "https://one/2");
}

#[test]
fn requests_of_all_collections_are_saved() {
    let mut harness = harness_with_tabs(&["One"]);
    click(&mut harness, "Add");
    click(&mut harness, "New collection…");
    fill(&mut harness, "Name", "Other");
    click(&mut harness, "Create");
    create_request(&mut harness, "Other", "Two");
    edit(&mut harness, "Tab One", "https://one");
    edit(&mut harness, "Tab Two", "https://two");
    shift_shortcut(&mut harness, Key::S);
    harness.get_by_label("Saved 2 requests");
    assert_eq!(url_on_disk(&harness, "one.json"), "https://one");
    let other = collection(&harness, "other");
    let two = other.request("two.json".as_ref()).unwrap();
    assert_eq!(two.value.url, "https://two");
}

#[test]
fn saving_all_names_new_requests_and_conflicts() {
    let mut harness = harness_with_tabs(&["One", "Two"]);
    edit(&mut harness, "Tab One", "https://ours");
    edit(&mut harness, "Tab Two", "https://two");
    shortcut(&mut harness, Key::T);
    request(&mut harness).name = "Draft".into();
    request(&mut harness).url = "https://draft".into();
    harness.run();
    change_on_disk(&harness, "one.json", "https://theirs");
    shift_shortcut(&mut harness, Key::S);
    let modifier = if cfg!(target_os = "macos") {
        "Cmd"
    } else {
        "Ctrl"
    };
    harness.get_by_label(&format!(
        "Saved 1 request. Not saved yet: \"Draft\". Changed on disk: \"One\". \
         Use {modifier}+S in their tabs."
    ));
    assert!(harness.query_by_label("Cancel").is_none());
    assert_eq!(url_on_disk(&harness, "one.json"), "https://theirs");
    assert_eq!(url_on_disk(&harness, "two.json"), "https://two");
    assert_eq!(request(&mut harness).url, "https://draft");
    assert_eq!(names(&harness, "api"), ["One", "Two"]);

    click(&mut harness, "Tab One");
    assert_eq!(request(&mut harness).url, "https://ours");
    shortcut(&mut harness, Key::S);
    harness.get_by_label("Keep mine");
}

#[test]
fn saving_all_moves_typed_secrets_out_of_the_files() {
    let bearer = |harness: &mut TestHarness, tab: &str, token: &str| {
        click(harness, tab);
        request(harness).auth = Auth::Bearer {
            token: token.into(),
        };
        harness.run();
    };
    let mut harness = harness_with_tabs(&["One", "Two", "Three"]);
    bearer(&mut harness, "Tab One", "hush-one");
    bearer(&mut harness, "Tab Two", "hush-two");
    shift_shortcut(&mut harness, Key::S);
    harness.get_by_label("Saved 2 requests");
    let hidden = harness.query_all_by_label_contains("Saved as secret");
    assert_eq!(hidden.count(), 1);
    assert_eq!(files_with(&harness, "hush"), [""; 0]);

    set_password(&mut harness);
    let mut harness = restart(harness);
    click(&mut harness, "Continue without secrets");
    click(&mut harness, "One");
    bearer(&mut harness, "Tab One", "hush-three");
    click(&mut harness, "Three");
    edit(&mut harness, "Tab Three", "https://three");
    shift_shortcut(&mut harness, Key::S);
    harness.get_by_label("Saved 1 request. Unlock your secrets first to save \"One\".");
    assert_eq!(url_on_disk(&harness, "three.json"), "https://three");
    assert_eq!(files_with(&harness, "hush"), [""; 0]);
}

#[test]
fn an_answer_goes_to_the_request_that_was_sent() {
    let delay = Duration::from_secs(2);
    let (_runtime, server) = server(ResponseTemplate::new(200).set_delay(delay));
    let url = server.uri();
    let send = |harness: &mut TestHarness| {
        request(harness).url.clone_from(&url);
        harness.step();
        harness.get_by_label("Send").click();
        wait_for(harness, "Cancel");
    };
    // The spinner never comes to rest.
    let click = |harness: &mut TestHarness, label: &str| {
        harness.get_by_label(label).click();
        harness.run_steps(4);
    };
    let menu = |harness: &mut TestHarness, row: &str, item: &str| {
        harness.get_by_label(row).click_secondary();
        harness.run_steps(4);
        harness.get_by_label(item).click();
        harness.run_steps(4);
    };
    let name = |harness: &mut TestHarness, name: &str| {
        harness
            .get_by_role_and_label(Role::TextInput, "Name")
            .focus();
        harness.run_steps(2);
        harness.key_press_modifiers(Modifiers::COMMAND, Key::A);
        harness.event(Event::Paste(name.into()));
        harness.run_steps(2);
        harness.key_press(Key::Enter);
        harness.run_steps(4);
    };
    let entry = format!("GET {url}");
    let mut harness = harness();
    create_collection(&mut harness, "Api");
    create_request(&mut harness, "Api", "Old");
    send(&mut harness);
    menu(&mut harness, "Old", "Rename…");
    name(&mut harness, "New");
    wait_for(&mut harness, "200 OK");
    harness.run();
    menu(&mut harness, "New", "History…");
    harness.get_by_label(&entry);
    click(&mut harness, "Close");

    // The file is gone before the answer is there.
    send(&mut harness);
    menu(&mut harness, "New", "Delete");
    wait_for(&mut harness, "200 OK");
    harness.run_steps(4);
    create_request(&mut harness, "Api", "New");
    menu(&mut harness, "New", "History…");
    harness.get_by_label_contains("Nothing yet.");
    click(&mut harness, "Close");
    menu(&mut harness, "Api", "History…");
    assert_eq!(harness.query_all_by_label(&entry).count(), 2);
}

#[test]
fn the_history_is_closed_while_the_secrets_are_locked() {
    let mut harness = harness();
    create_collection(&mut harness, "Api");
    create_request(&mut harness, "Api", "Users");
    set_password(&mut harness);
    let mut harness = restart(harness);
    click(&mut harness, "Continue without secrets");
    click(&mut harness, "Preferences");
    assert!(!is_enabled(&harness, "History of unsaved requests…"));
    harness.key_press(Key::Escape);
    harness.run();
    click(&mut harness, "Users");
    assert!(!is_enabled(&harness, "History of this request"));
    harness.get_by_label("Users").click_secondary();
    harness.run();
    assert!(!is_enabled(&harness, "History…"));
}

#[test]
fn the_history_button_fits_into_narrow_windows() {
    let (_runtime, server) = server(ResponseTemplate::new(200).set_body_string("{\"a\":1}"));
    let mut harness = harness();
    create_collection(&mut harness, "Api");
    create_request(&mut harness, "Api", "Users");
    send_to(&mut harness, &server.uri());
    for size in [[1400.0, 800.0], [830.0, 600.0], [600.0, 420.0]] {
        harness.set_size(size.into());
        harness.run();
        let button = harness.get_by_label("History of this request").rect();
        assert!(harness.ctx.content_rect().contains_rect(button), "{size:?}");
        let save = harness.get_all_by_label("Save").last().unwrap().rect();
        assert!(!button.intersects(save), "{size:?}");
    }
}

#[test]
fn events_are_shown_while_they_arrive_and_stay_after_cancel() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let listener = runtime
        .block_on(tokio::net::TcpListener::bind("127.0.0.1:0"))
        .unwrap();
    let url = format!("http://{}/events", listener.local_addr().unwrap());
    runtime.spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let _ = stream.read(&mut [0; 4096]).await.unwrap();
        let answer = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\r\n\
                      event: price\nid: 9\ndata: {\"a\":1}\n\ndata: second\n\n";
        stream.write_all(answer.as_bytes()).await.unwrap();
        std::future::pending::<()>().await;
    });
    let mut harness = harness();
    create_collection(&mut harness, "Api");
    create_request(&mut harness, "Api", "Prices");
    request(&mut harness).url = url;
    click(&mut harness, "Send");
    wait_for(&mut harness, "Received price: {\"a\":1}");
    harness.get_by_label("Received: second");
    harness.get_by_label("Receiving");
    fill(&mut harness, "Filter messages", "PRICE");
    assert!(harness.query_by_label("Received: second").is_none());
    click(&mut harness, "Received price: {\"a\":1}");
    harness.get_by_label("ID 9");
    click(&mut harness, "Headers 1");
    harness.get_by_label("text/event-stream");
    click(&mut harness, "Request");
    harness.get_by_label("user-agent");
    click(&mut harness, "Events");

    click(&mut harness, "Cancel");
    wait_for(&mut harness, "Closed");
    harness.get_by_label("Received price: {\"a\":1}");
    harness.get_by_label("Send");
}

/// Sends every message back.
fn echo_server() -> (tokio::runtime::Runtime, String) {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let listener = runtime
        .block_on(tokio::net::TcpListener::bind("127.0.0.1:0"))
        .unwrap();
    let url = format!("ws://{}/live", listener.local_addr().unwrap());
    runtime.spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let mut socket = tokio_tungstenite::accept_async(stream).await.unwrap();
            while let Some(Ok(message)) = socket.next().await {
                if message.is_text() {
                    socket.send(message).await.unwrap();
                }
            }
        }
    });
    (runtime, url)
}

#[test]
fn messages_are_sent_over_a_websocket() {
    let (_runtime, url) = echo_server();
    let mut harness = harness();
    // The address alone changes the kind of request.
    fill(&mut harness, "URL", &url);
    click(&mut harness, "Messages");
    request(&mut harness).variables = vec![Variable::new("id", "7")];
    fill(&mut harness, "Message", "{\"id\":{{id}}}");
    click(&mut harness, "Connect");
    wait_for(&mut harness, "Note: Connected");
    click(&mut harness, "Send message");
    wait_for(&mut harness, "Received: {\"id\":7}");
    harness.get_by_label("Sent: {\"id\":7}");

    click(&mut harness, "New message");
    fill(&mut harness, "Message", "second");
    harness.key_press_modifiers(Modifiers::COMMAND, Key::Enter);
    wait_for(&mut harness, "Received: second");
    fill(&mut harness, "Filter messages", "SEC");
    assert!(harness.query_by_label("Received: {\"id\":7}").is_none());
    click(&mut harness, "Received: second");
    harness.get_by_label("Hide");

    click(&mut harness, "Disconnect");
    let start = Instant::now();
    while harness.query_by_label("Connect").is_none() {
        assert!(start.elapsed() < Duration::from_secs(15));
        harness.step();
    }
    let mut harness = restart(harness);
    let Body::WebSocket { messages } = &request(&mut harness).body else {
        panic!("not a WebSocket");
    };
    assert_eq!(messages.len(), 2);
}

#[test]
#[ignore = "measures time, needs a release build"]
fn a_flood_of_messages_stays_smooth() {
    const PER_SECOND: u32 = 5_000;
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let listener = runtime
        .block_on(tokio::net::TcpListener::bind("127.0.0.1:0"))
        .unwrap();
    let url = format!("ws://{}", listener.local_addr().unwrap());
    runtime.spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let mut socket = tokio_tungstenite::accept_async(stream).await.unwrap();
        let start = Instant::now();
        for number in 0_u32.. {
            let text = format!(r#"{{"event": "price", "number": {number}}}"#);
            if socket.send(text.into()).await.is_err() {
                return;
            }
            // A pause after each message would be too long for this rate.
            if number % 50 == 0 {
                let due = Duration::from_secs(1) * number / PER_SECOND;
                tokio::time::sleep(due.saturating_sub(start.elapsed())).await;
            }
        }
    });
    let mut harness = harness();
    fill(&mut harness, "URL", &url);
    click(&mut harness, "Connect");
    wait_for(&mut harness, "Disconnect");
    let start = Instant::now();
    let mut frames = Vec::new();
    while start.elapsed() < Duration::from_secs(4) {
        let frame = Instant::now();
        harness.step();
        frames.push(frame.elapsed());
        std::thread::sleep(Duration::from_millis(10));
    }
    frames.sort();
    let slow = frames[frames.len() * 99 / 100];
    println!("frame median {:?}, 99% {slow:?}", frames[frames.len() / 2]);
    harness.get_by_label_contains("older removed");
    assert!(slow < Duration::from_millis(16), "{slow:?}");
}

fn import(harness: &mut TestHarness, name: &str, text: &str) {
    let path = harness.state().dir.path().join(name);
    std::fs::write(&path, text).unwrap();
    harness.state_mut().app.as_mut().unwrap().import(&path);
    harness.run();
}

#[test]
fn an_openapi_file_becomes_a_collection() {
    let (runtime, server) = server(ResponseTemplate::new(200));
    let mut harness = harness();
    let api = format!(
        r"
openapi: 3.0.3
info: {{ title: Shop }}
servers: [{{ url: {} }}, {{ url: https://test.shop.io, description: Test }}]
paths:
  /users/{{id}}:
    delete:
      summary: Remove
      parameters:
        - {{ name: id, in: path, required: true, schema: {{ type: string }} }}
        - {{ name: X-Api-Key, in: header, required: true, example: hush-1 }}
        - {{ name: force, in: query, example: true }}
",
        server.uri()
    );
    import(&mut harness, "shop.yaml", &api);
    harness.get_by_label("Added 1 request and 1 environment to \"Shop\".");
    click(&mut harness, "OK");
    let store = collection(&harness, "shop");
    assert_eq!(store.environment("test.json").unwrap().name, "Test");
    for entry in std::fs::read_dir(store.root()).unwrap() {
        let path = entry.unwrap().path();
        if path.is_file() {
            let text = std::fs::read_to_string(&path).unwrap();
            assert!(!text.contains("hush"), "{}: {text}", path.display());
        }
    }

    click(&mut harness, "Remove");
    click(&mut harness, "Send");
    wait_for(&mut harness, "The variable {{id}} has no value yet");
    assert_eq!(
        runtime.block_on(server.received_requests()).unwrap().len(),
        0
    );
    let variables = &mut request(&mut harness).variables;
    let id = variables.iter_mut().find(|variable| variable.name == "id");
    id.unwrap().value = "7".into();
    click(&mut harness, "Send");
    wait_for(&mut harness, "200 OK");
    let received = runtime.block_on(server.received_requests()).unwrap();
    assert_eq!(received[0].url.path(), "/users/7");
    assert_eq!(received[0].url.query(), None);
    assert_eq!(received[0].headers["x-api-key"], "hush-1");
}

#[test]
fn an_import_is_summarized_and_its_files_are_confirmed() {
    let (runtime, server) = server(ResponseTemplate::new(200));
    let mut harness = harness();
    let secret = harness.state().dir.path().join("private.txt");
    std::fs::write(&secret, "private").unwrap();
    let mut upload = Request {
        name: "Upload".into(),
        method: "POST".into(),
        url: server.uri(),
        ..Request::default()
    };
    upload.body = Body::File {
        path: secret.display().to_string(),
        content_type: String::new(),
    };
    let request = Item::Request(Box::new(upload));
    let mut bundle = Bundle {
        collection: Some(Settings {
            name: "Shared".into(),
            ..Settings::default()
        }),
        items: vec![request.clone()],
        ..Bundle::default()
    };
    import(&mut harness, "all.json", &bundle.to_json());
    harness.get_by_label("Added 1 request and 0 environments to \"Shared\".");
    harness.get_by_label_contains("private.txt");
    click(&mut harness, "OK");
    click(&mut harness, "Upload");
    click(&mut harness, "Send");
    harness.get_by_label_contains("This request was imported and sends the file");
    assert!(
        runtime
            .block_on(server.received_requests())
            .unwrap()
            .is_empty()
    );
    click(&mut harness, "Send anyway");
    wait_for(&mut harness, "200 OK");
    click(&mut harness, "Send");
    wait_for(&mut harness, "200 OK");

    // A single request goes into the collection that is in use.
    bundle.collection = None;
    import(&mut harness, "one.json", &bundle.to_json());
    click(&mut harness, "OK");
    assert_eq!(names(&harness, "shared"), ["Upload", "Upload"]);
    import(&mut harness, "bad.json", "{}");
    harness.get_by_label("askpad does not know this kind of file");

    choose(&mut harness, "Shared", "Export…");
    harness.get_by_label("Choose file…");
}

fn shortcut(harness: &mut TestHarness, key: Key) {
    harness.key_press_modifiers(Modifiers::COMMAND, key);
    harness.run();
}

#[test]
fn the_response_can_be_searched() {
    let body = r#"{"a": "Needle", "b": ["needle", 1], "errors": [{}]}"#;
    let (_runtime, server) =
        server(ResponseTemplate::new(200).set_body_raw(body, "application/json"));
    let mut harness = harness();
    let request = request(&mut harness);
    request.url = server.uri();
    request.body = Body::GraphQl {
        query: "{a}".into(),
        variables: String::new(),
    };
    click(&mut harness, "Send");
    wait_for(&mut harness, "1 GraphQL error");
    shortcut(&mut harness, Key::F);
    harness.event(Event::Text("needle".into()));
    harness.run();
    harness.get_by_label("1 of 2");
    harness.key_press(Key::Enter);
    harness.run();
    harness.get_by_label("2 of 2");
    click(&mut harness, "Next");
    harness.get_by_label("1 of 2");
    harness.get_by_label("Find in the response").focus();
    harness.run();
    harness.key_press(Key::Escape);
    harness.run();
    assert!(harness.query_by_label("Find in the response").is_none());
}

/// Checks that a search marks these places of an editor, given in bytes, and the current one
/// more strongly.
fn assert_marks(harness: &TestHarness, name: &str, current: Range<usize>, others: &[Range<usize>]) {
    let editor = editor(harness, name);
    let shapes = || harness.output().shapes.iter().map(|clipped| &clipped.shape);
    let (position, galley) = shapes()
        .filter_map(|shape| match shape {
            Shape::Text(text) if editor.contains(text.pos) => Some((text.pos, &text.galley)),
            _ => None,
        })
        .max_by_key(|(_, galley)| galley.text().len())
        .unwrap();
    let text = galley.text();
    let rect_of = |found: &Range<usize>| {
        let place = |offset: usize| {
            let characters = text[..offset].chars().count();
            let place = galley.pos_from_cursor(CCursor::new(characters));
            place.translate(position.to_vec2())
        };
        place(found.start).union(place(found.end))
    };
    let mut marks = shapes()
        .filter_map(|shape| match shape {
            Shape::Vec(shapes) => Some(shapes),
            _ => None,
        })
        .flatten()
        .filter_map(|shape| match shape {
            Shape::Rect(shape) if editor.contains_rect(shape.rect) && shape.rect != editor => {
                Some((shape.rect, shape.fill))
            }
            _ => None,
        })
        .collect::<Vec<_>>();
    let strongest = marks.iter().map(|(_, color)| color.a()).max().unwrap();
    let at = marks.iter().position(|(_, color)| color.a() == strongest);
    assert_eq!(marks.remove(at.unwrap()).0, rect_of(&current));
    assert!(marks.iter().all(|(_, color)| color.a() < strongest));
    let marks: Vec<_> = marks.into_iter().map(|(rect, _)| rect).collect();
    assert_eq!(marks, others.iter().map(rect_of).collect::<Vec<_>>());
}

fn search_body(harness: &mut TestHarness, editor: &str, text: &str) {
    harness.get_by_label(editor).focus();
    harness.run();
    shortcut(harness, Key::F);
    fill(harness, "Find in the body", text);
}

#[test]
fn the_body_can_be_searched_with_the_keyboard() {
    let mut harness = harness();
    let text = "{\n  \"a\": \"Needle\",\n  \"b\": \"needle\",\n  \"c\": \"NEEDLE\"\n}";
    show_body(&mut harness, Body::Json { text: text.into() });
    shortcut(&mut harness, Key::F);
    assert!(harness.query_by_label("Find in the body").is_none());

    harness.get_by_label("JSON body").focus();
    harness.run();
    harness.key_press_modifiers(Modifiers::COMMAND, Key::ArrowUp);
    harness.run();
    shortcut(&mut harness, Key::F);
    harness.event(Event::Text("needle".into()));
    harness.run();
    harness.get_by_label("1 of 3");
    let places: Vec<_> = [10, 27, 44].map(|start| start..start + 6).into();
    for place in &places {
        assert!(text[place.clone()].eq_ignore_ascii_case("needle"));
    }
    assert_marks(&harness, "JSON body", places[0].clone(), &places[1..]);
    harness.key_press(Key::Enter);
    harness.run();
    harness.get_by_label("2 of 3");
    let others = [places[0].clone(), places[2].clone()];
    assert_marks(&harness, "JSON body", places[1].clone(), &others);
    for _ in 0..2 {
        harness.key_press_modifiers(Modifiers::SHIFT, Key::Enter);
        harness.run();
    }
    harness.get_by_label("3 of 3");
    click(&mut harness, "Next");
    harness.get_by_label("1 of 3");
    click(&mut harness, "Previous");
    click(&mut harness, "Previous");
    harness.get_by_label("2 of 3");

    // The shortcut still belongs to the body, and the user goes on typing at the match.
    shortcut(&mut harness, Key::F);
    harness.key_press(Key::Escape);
    harness.run();
    assert!(harness.query_by_label("Find in the body").is_none());
    assert_eq!(value_of(&harness, "JSON body"), text);
    harness.event(Event::Text("!".into()));
    harness.run();
    let expected = text.replace("needle", "needle!");
    assert_eq!(value_of(&harness, "JSON body"), expected);
}

#[test]
fn a_search_that_finds_nothing_leaves_the_cursor() {
    let mut harness = harness();
    let content_type = String::new();
    let text = "one two".to_owned();
    show_body(&mut harness, Body::Text { text, content_type });
    harness.get_by_label("Text body").focus();
    harness.run();
    harness.key_press_modifiers(Modifiers::COMMAND, Key::ArrowUp);
    harness.run();
    click(&mut harness, "Search the body");
    harness.event(Event::Text("three".into()));
    harness.run();
    harness.get_by_label("Not found");
    // The key that presses the button must not reach the text.
    harness.get_by_label("Close search").focus();
    harness.run();
    harness.key_press(Key::Enter);
    harness.run();
    assert!(harness.query_by_label("Find in the body").is_none());
    harness.event(Event::Text("0".into()));
    harness.run();
    assert_eq!(value_of(&harness, "Text body"), "0one two");
}

#[test]
fn a_search_follows_changes_of_the_body() {
    let mut harness = harness();
    let text = r#"{"a":"x","b":"x"}"#.to_owned();
    show_body(&mut harness, Body::Json { text });
    search_body(&mut harness, "JSON body", "x");
    harness.get_by_label("1 of 2");
    click(&mut harness, "Next");
    harness.get_by_label("2 of 2");
    click(&mut harness, "Format");
    harness.get_by_label("2 of 2");
    let text = value_of(&harness, "JSON body");
    let places: Vec<_> = text.match_indices('x').map(|(at, _)| at..at + 1).collect();
    assert_marks(&harness, "JSON body", places[1].clone(), &places[..1]);

    harness.get_by_label("JSON body").focus();
    harness.run();
    harness.key_press_modifiers(Modifiers::COMMAND, Key::ArrowUp);
    harness.run();
    harness.event(Event::Text("xx".into()));
    harness.run();
    harness.get_by_label("4 of 4");
    fill(&mut harness, "JSON body", "{}");
    harness.get_by_label("Not found");

    // Another type of body starts without a search.
    request(&mut harness).body = Body::Json { text: "x".into() };
    harness.run();
    harness.get_by_label("1 of 1");
    click(&mut harness, "Body type");
    click(&mut harness, "Text");
    assert!(harness.query_by_label("Find in the body").is_none());
}

#[test]
fn every_text_body_can_be_searched() {
    let mut harness = harness();
    let text = "find me".to_owned();
    let content_type = String::new();
    let body = Body::Text {
        text: text.clone(),
        content_type,
    };
    show_body(&mut harness, body);
    search_body(&mut harness, "Text body", "ME");
    assert_marks(&harness, "Text body", 5..7, &[]);

    let body = Body::GraphQl {
        query: text.clone(),
        variables: "me me".into(),
    };
    show_body(&mut harness, body);
    search_body(&mut harness, "GraphQL query", "me");
    harness.get_by_label("1 of 1");
    assert_marks(&harness, "GraphQL query", 5..7, &[]);
    // The field with the cursor is searched, also with the button.
    harness.get_by_label("GraphQL variables").focus();
    harness.run();
    click(&mut harness, "Search the body");
    harness.event(Event::Text("me".into()));
    harness.run();
    harness.get_by_label_contains(" of 2");
    let bar = harness.get_by_label("Find in the body").rect();
    assert!(bar.top() > editor(&harness, "GraphQL query").top());

    request(&mut harness).body = Body::WebSocket {
        messages: vec![Message {
            text,
            ..Message::default()
        }],
    };
    harness.run();
    search_body(&mut harness, "Message", "me");
    assert_marks(&harness, "Message", 5..7, &[]);
}

#[test]
fn matches_are_marked_after_characters_of_any_size() {
    let mut harness = harness();
    let text = format!("👩‍💻 äöü 日本 Über\n{} über\n🎉Ü", "é ".repeat(200));
    let places: Vec<_> = text
        .char_indices()
        .filter(|(_, character)| "üÜ".contains(*character))
        .map(|(at, character)| at..at + character.len_utf8())
        .collect();
    let content_type = String::new();
    show_body(&mut harness, Body::Text { text, content_type });
    harness.get_by_label("Text body").focus();
    harness.run();
    harness.key_press_modifiers(Modifiers::COMMAND, Key::ArrowUp);
    harness.run();
    search_body(&mut harness, "Text body", "ü");
    harness.get_by_label("1 of 4");
    assert_marks(&harness, "Text body", places[0].clone(), &places[1..]);
    click(&mut harness, "Previous");
    harness.key_press(Key::Escape);
    harness.run();
    harness.event(Event::Text("!".into()));
    harness.run();
    assert!(value_of(&harness, "Text body").ends_with("🎉Ü!"));
}

/// Texts of this size have no colors.
#[test]
fn a_match_far_away_is_scrolled_into_view() {
    let mut harness = harness();
    let mut lines = vec!["a line that is a bit longer"; 12_000];
    lines[9_000] = "needle";
    lines[11_000] = "Needle";
    let content_type = String::new();
    let text = lines.join("\n");
    assert!(text.len() > 300_000);
    show_body(&mut harness, Body::Text { text, content_type });
    let is_visible = |harness: &TestHarness, line: usize| {
        let numbers = line_numbers(harness, "Text body");
        let numbers: Vec<_> = numbers.into_iter().map(|(number, ..)| number).collect();
        numbers.first().is_some_and(|first| *first < line)
            && numbers.last().is_some_and(|last| *last > line)
    };
    click(&mut harness, "Search the body");
    harness.event(Event::Text("needle".into()));
    harness.run();
    harness.get_by_label("1 of 2");
    assert!(is_visible(&harness, 9_001));
    harness.key_press(Key::Enter);
    harness.run();
    assert!(is_visible(&harness, 11_001));
    harness.key_press(Key::Enter);
    harness.run();
    assert!(is_visible(&harness, 9_001));
}

#[test]
fn the_cursor_decides_what_is_searched() {
    let (_runtime, server) =
        server(ResponseTemplate::new(200).set_body_raw("needle", "text/plain"));
    let mut harness = harness();
    let url = server.uri();
    let text = "\"needle needle\"".to_owned();
    show_body(&mut harness, Body::Json { text });
    request(&mut harness).url = url;
    click(&mut harness, "Send");
    wait_for(&mut harness, "200 OK");
    search_body(&mut harness, "JSON body", "needle");
    harness.get_by_label_contains(" of 2");
    assert!(harness.query_by_label("Find in the response").is_none());

    // The focus is in the bar, and the mouse does not take it away.
    click(&mut harness, "Next");
    shortcut(&mut harness, Key::F);
    assert!(harness.query_by_label("Find in the response").is_none());

    harness.get_by_label("URL").focus();
    harness.run();
    shortcut(&mut harness, Key::F);
    harness.event(Event::Text("needle".into()));
    harness.run();
    harness.get_by_label("1 of 1");
    harness.get_by_label("Find in the body");
    harness.key_press(Key::Escape);
    harness.run();
    assert!(harness.query_by_label("Find in the response").is_none());
    harness.get_by_label("Find in the body");
}

#[test]
fn the_search_of_the_body_fits_into_narrow_windows() {
    let text = "a ".repeat(6_000);
    for width in [720.0, 960.0, 1_100.0] {
        for (name, body) in [
            ("JSON body", Body::Json { text: text.clone() }),
            (
                "Text body",
                Body::Text {
                    text: text.clone(),
                    content_type: "text/plain".into(),
                },
            ),
            (
                "Message",
                Body::WebSocket {
                    messages: vec![Message {
                        text: text.clone(),
                        ..Message::default()
                    }],
                },
            ),
        ] {
            let mut harness = harness();
            harness.set_size([width, 800.0].into());
            show_body(&mut harness, body);
            let usual = editor(&harness, name);
            click(&mut harness, "Search the body");
            harness.event(Event::Text("a".into()));
            harness.run();
            harness.get_by_label("1 of 6000");
            let now = editor(&harness, name);
            assert_eq!(now.x_range(), usual.x_range(), "{name} {width}");
            for label in ["Search the body", "Find in the body", "Close search"] {
                let rect = harness.get_by_label(label).rect();
                assert!(rect.right() <= now.right(), "{name} {width} {label}");
            }
            assert!(harness.get_by_label("Find in the body").rect().width() > 60.0);
            harness.set_size([240.0, 140.0].into());
            harness.run();
        }
    }
}

fn json_text() -> String {
    let text = r#"{"first":{"name":"👩‍💻 Zoë","ids":[1,2]},"last":[{"id":"{{id}}"}]}"#;
    askpad_core::json::format(text).unwrap()
}

/// What an editor shows, with the summaries of the folded parts.
fn shown_in(harness: &TestHarness, name: &str) -> String {
    let editor = editor(harness, name);
    let shapes = harness.output().shapes.iter();
    let texts: Vec<_> = shapes
        .filter_map(|clipped| match &clipped.shape {
            Shape::Text(text) if editor.intersects(text.visual_bounding_rect()) => Some(text),
            _ => None,
        })
        .collect();
    let whole = value_of(harness, name);
    let body = texts.iter().find(|text| text.galley.text() == whole);
    let body = body.expect("the editor draws its text");
    let mut shown = String::new();
    let mut characters = whole.chars();
    for row in &body.galley.rows {
        let count = row.char_count_including_newline().0;
        let text: String = characters.by_ref().take(count).collect();
        if row.height() == 0.0 {
            continue;
        }
        shown.push_str(text.trim_end_matches('\n'));
        let place = body.pos + row.rect().right_top().to_vec2();
        let summary = texts
            .iter()
            .find(|text| text.galley.text().starts_with(" … ") && text.pos.distance(place) < 1.0);
        if let Some(summary) = summary {
            shown.push_str(summary.galley.text());
        }
        if row.ends_with_newline {
            shown.push('\n');
        }
    }
    let ends_hidden = body.galley.rows.last().unwrap().height() == 0.0;
    shown.truncate(shown.len() - usize::from(ends_hidden && shown.ends_with('\n')));
    shown
}

fn fold_all(harness: &mut TestHarness, editor: &str) {
    click(harness, &format!("Fold: {editor}"));
    click(harness, "Fold all");
}

fn press(harness: &mut TestHarness, key: Key) {
    harness.key_press(key);
    harness.run();
}

fn type_text(harness: &mut TestHarness, text: &str) {
    harness.event(Event::Text(text.into()));
    harness.run();
}

const FOLDED: &str = "{\n  \"first\": { … } 2 items\n  \"last\": [ … ] 1 item\n}";

#[test]
fn a_folded_body_is_sent_saved_and_copied_as_a_whole() {
    let (runtime, server) = server(ResponseTemplate::new(200));
    let mut harness = harness_with_tabs(&["Users"]);
    request(&mut harness).url = server.uri();
    request(&mut harness).method = "POST".into();
    let text = json_text().replace("{{id}}", "7");
    show_body(&mut harness, Body::Json { text: text.clone() });
    assert_eq!(shown_in(&harness, "JSON body"), text);
    fold_all(&mut harness, "JSON body");
    assert_eq!(shown_in(&harness, "JSON body"), FOLDED);
    assert_eq!(value_of(&harness, "JSON body"), text);
    let numbers = line_numbers(&harness, "JSON body").into_iter();
    let numbers: Vec<_> = numbers.map(|(number, ..)| number).collect();
    assert_eq!(numbers, [1, 2, 9, 14]);

    shortcut(&mut harness, Key::S);
    let saved = collection(&harness, "api");
    let saved = saved.request("users.json".as_ref()).unwrap();
    assert_eq!(saved.value.body, Body::Json { text: text.clone() });
    shortcut(&mut harness, Key::Enter);
    wait_for(&mut harness, "200 OK");
    let received = runtime.block_on(server.received_requests()).unwrap();
    assert_eq!(String::from_utf8_lossy(&received[0].body), text);
    assert_eq!(shown_in(&harness, "JSON body"), FOLDED);

    // Also if the end of the text is hidden.
    for is_root_folded in [false, true] {
        if is_root_folded {
            click(&mut harness, "Fold line 1 of the body");
            assert_eq!(shown_in(&harness, "JSON body"), "{ … } 2 items");
        }
        harness.get_by_label("JSON body").focus();
        harness.run();
        shortcut(&mut harness, Key::A);
        harness.event(Event::Copy);
        harness.step();
        assert_eq!(copied(&harness).as_deref(), Some(text.as_str()));
    }
}

#[test]
fn a_body_can_be_edited_while_parts_are_folded() {
    let mut harness = harness();
    let text = json_text();
    show_body(&mut harness, Body::Json { text: text.clone() });
    fold_all(&mut harness, "JSON body");
    harness.get_by_label("JSON body").focus();
    harness.run();
    harness.key_press_modifiers(Modifiers::COMMAND, Key::ArrowUp);
    harness.run();

    // The arrow keys jump over what is hidden, and keep their column.
    press(&mut harness, Key::ArrowDown);
    press(&mut harness, Key::ArrowRight);
    press(&mut harness, Key::ArrowRight);
    press(&mut harness, Key::ArrowDown);
    type_text(&mut harness, "|");
    let expected = text.replace("  \"last\"", "  |\"last\"");
    assert_eq!(value_of(&harness, "JSON body"), expected);
    press(&mut harness, Key::Backspace);
    press(&mut harness, Key::ArrowUp);
    type_text(&mut harness, "|");
    let expected = text.replace("  \"first\"", "  |\"first\"");
    assert_eq!(value_of(&harness, "JSON body"), expected);
    press(&mut harness, Key::Backspace);
    press(&mut harness, Key::End);
    press(&mut harness, Key::ArrowRight);
    type_text(&mut harness, "|");
    let expected = text.replace("  \"last\"", "|  \"last\"");
    assert_eq!(value_of(&harness, "JSON body"), expected);
    press(&mut harness, Key::Backspace);
    press(&mut harness, Key::ArrowLeft);
    type_text(&mut harness, " ");
    let expected = text.replace("\"first\": {", "\"first\": { ");
    assert_eq!(value_of(&harness, "JSON body"), expected);
    press(&mut harness, Key::Backspace);
    assert_eq!(value_of(&harness, "JSON body"), text);
    assert_eq!(shown_in(&harness, "JSON body"), FOLDED);

    // New lines above keep both parts folded.
    harness.key_press_modifiers(Modifiers::COMMAND, Key::ArrowUp);
    harness.run();
    press(&mut harness, Key::End);
    harness.event(Event::Paste("\n\n  \"new\": 1,".into()));
    harness.run();
    let shown = FOLDED.replacen("{\n", "{\n\n  \"new\": 1,\n", 1);
    assert_eq!(shown_in(&harness, "JSON body"), shown);
    let with_new = text.replacen("{\n", "{\n\n  \"new\": 1,\n", 1);
    assert_eq!(value_of(&harness, "JSON body"), with_new);

    // Undoing brings back the whole text, also after a selection over a folded part.
    shortcut(&mut harness, Key::A);
    press(&mut harness, Key::Delete);
    assert_eq!(value_of(&harness, "JSON body"), "");
    shortcut(&mut harness, Key::Z);
    assert_eq!(value_of(&harness, "JSON body"), with_new);
}

#[test]
fn a_change_next_to_hidden_lines_is_shown() {
    let text = json_text();
    let first_open = text.split("\"last\"").next().unwrap().to_owned();
    for (keys, change, expected) in [
        // At the end of the line that is left of the part.
        (
            &[Key::ArrowDown, Key::End][..],
            Key::Enter,
            first_open.replace("\"first\": {", "\"first\": {\n"),
        ),
        (
            &[Key::ArrowDown, Key::End],
            Key::Delete,
            first_open.replace("\"first\": {\n", "\"first\": {"),
        ),
    ] {
        let mut harness = harness();
        show_body(&mut harness, Body::Json { text: text.clone() });
        fold_all(&mut harness, "JSON body");
        harness.get_by_label("JSON body").focus();
        harness.run();
        harness.key_press_modifiers(Modifiers::COMMAND, Key::ArrowUp);
        harness.run();
        for key in keys {
            press(&mut harness, *key);
        }
        press(&mut harness, change);
        assert!(value_of(&harness, "JSON body").starts_with(&expected));
        // The list inside is still folded.
        let ids = expected.find("[\n").unwrap()..=expected.find(']').unwrap();
        let mut expected = expected;
        expected.replace_range(ids, "[ … ] 2 items");
        let shown = shown_in(&harness, "JSON body");
        assert!(shown.starts_with(&expected), "{change:?}: {shown}");
        assert!(shown.ends_with("\"last\": [ … ] 1 item\n}"), "{shown}");
    }
}

/// The end of the part moves into a line that has more, so it cannot be hidden any longer.
#[test]
fn a_line_below_hidden_lines_can_be_joined_with_them() {
    let mut harness = harness();
    let text = json_text();
    show_body(&mut harness, Body::Json { text: text.clone() });
    fold_all(&mut harness, "JSON body");
    harness.get_by_label("JSON body").focus();
    harness.run();
    harness.key_press_modifiers(Modifiers::COMMAND, Key::ArrowUp);
    harness.run();
    for key in [Key::ArrowDown, Key::ArrowDown, Key::Home, Key::Backspace] {
        press(&mut harness, key);
    }
    let shown = "{\n  \"first\": { … 2 items\n  },  \"last\": [ … ] 1 item\n}";
    assert_eq!(shown_in(&harness, "JSON body"), shown);
    let joined = text.replace("  },\n", "  },");
    assert_eq!(value_of(&harness, "JSON body"), joined);
}

/// Goes to random places of a text with random folded parts.
#[test]
fn the_cursor_is_never_in_a_hidden_line() {
    let mut harness = harness();
    let text = json_text();
    show_body(&mut harness, Body::Json { text: text.clone() });
    harness.get_by_label("JSON body").focus();
    harness.run();
    let mut seed = 7_u32;
    let mut random = |count: usize| {
        seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12_345);
        (seed >> 16) as usize % count
    };
    let keys = [
        Key::ArrowDown,
        Key::ArrowUp,
        Key::ArrowLeft,
        Key::ArrowRight,
        Key::Home,
        Key::End,
    ];
    for step in 0..80 {
        let line = [1, 2, 4, 9, 10][random(5)];
        let arrow = format!("line {line} of the body");
        let arrow = harness.query_by_label_contains(&arrow);
        if let Some(arrow) = arrow.filter(|_| step % 3 == 0) {
            arrow.click();
            harness.run();
        }
        let modifiers = [Modifiers::NONE, Modifiers::NONE, Modifiers::COMMAND][random(3)];
        harness.key_press_modifiers(modifiers, keys[random(keys.len())]);
        harness.run();
        let before = shown_in(&harness, "JSON body");
        type_text(&mut harness, "|");
        assert_eq!(value_of(&harness, "JSON body").replace('|', ""), text);
        let shown = shown_in(&harness, "JSON body");
        assert!(shown.contains('|'), "{step}: {shown}");
        press(&mut harness, Key::Backspace);
        assert_eq!(shown_in(&harness, "JSON body"), before, "{step}");
        assert_eq!(value_of(&harness, "JSON body"), text);
    }
}

#[test]
fn a_body_is_folded_with_the_keyboard_only() {
    let mut harness = harness();
    let text = json_text();
    show_body(&mut harness, Body::Json { text: text.clone() });
    harness.get_by_label("JSON body").focus();
    harness.run();
    press(&mut harness, Key::Escape);
    let arrow = "Fold line 4 of the body";
    for _ in 0..3 {
        if harness.get_by_label(arrow).is_focused() {
            break;
        }
        press(&mut harness, Key::Tab);
    }
    press(&mut harness, Key::Space);
    let shown = shown_in(&harness, "JSON body");
    assert!(shown.contains("\"ids\": [ … ] 2 items\n  },"), "{shown}");
    assert!(
        harness
            .get_by_label("Unfold line 4 of the body")
            .is_focused()
    );
    press(&mut harness, Key::Enter);
    assert_eq!(shown_in(&harness, "JSON body"), text);
}

#[test]
fn a_selection_can_go_over_a_folded_part() {
    let mut harness = harness();
    let text = json_text();
    show_body(&mut harness, Body::Json { text: text.clone() });
    fold_all(&mut harness, "JSON body");
    harness.get_by_label("JSON body").focus();
    harness.run();
    harness.key_press_modifiers(Modifiers::COMMAND, Key::ArrowUp);
    harness.run();
    press(&mut harness, Key::ArrowDown);
    harness.key_press_modifiers(Modifiers::SHIFT, Key::ArrowDown);
    harness.run();
    harness.event(Event::Copy);
    harness.step();
    let start = text.find("  \"first\"").unwrap();
    let end = text.find("  \"last\"").unwrap();
    assert_eq!(copied(&harness).as_deref(), Some(&text[start..end]));
    harness.event(Event::Cut);
    harness.run();
    let rest = format!("{}{}", &text[..start], &text[end..]);
    assert_eq!(value_of(&harness, "JSON body"), rest);
    assert_eq!(
        shown_in(&harness, "JSON body"),
        "{\n  \"last\": [ … ] 1 item\n}"
    );
}

#[test]
fn a_search_opens_the_folded_parts_of_a_body() {
    let mut harness = harness();
    let text = "{\n  \"a\": [\n    \"me me\"\n  ],\n  \"b\": \"me\"\n}".to_owned();
    show_body(&mut harness, Body::Json { text: text.clone() });
    fold_all(&mut harness, "JSON body");
    harness.get_by_label("JSON body").focus();
    harness.run();
    harness.key_press_modifiers(Modifiers::COMMAND, Key::ArrowDown);
    harness.run();
    press(&mut harness, Key::ArrowUp);
    press(&mut harness, Key::Home);
    shortcut(&mut harness, Key::F);
    type_text(&mut harness, "me");
    harness.get_by_label("3 of 3");
    let folded = "{\n  \"a\": [ … ] 1 item\n  \"b\": \"me\"\n}";
    assert_eq!(shown_in(&harness, "JSON body"), folded);
    click(&mut harness, "Previous");
    harness.get_by_label("2 of 3");
    assert_eq!(shown_in(&harness, "JSON body"), text);
    let place = |number: usize| {
        let (start, found) = text.match_indices("me").nth(number).unwrap();
        start..start + found.len()
    };
    assert_marks(&harness, "JSON body", place(1), &[place(0), place(2)]);
    press(&mut harness, Key::Escape);
    type_text(&mut harness, "|");
    assert!(value_of(&harness, "JSON body").contains("\"me me|\""));
}

#[test]
fn a_folded_body_follows_every_change() {
    let mut harness = harness_with_tabs(&["One", "Two"]);
    let json = |text: &str| Body::Json { text: text.into() };
    show_body(&mut harness, json("{\n\"two\": 2}"));
    click(&mut harness, "Fold line 1 of the body");
    click(&mut harness, "Tab One");
    show_body(&mut harness, json("{\n\"one\": 1\n}"));
    assert_eq!(shown_in(&harness, "JSON body"), "{\n\"one\": 1\n}");
    click(&mut harness, "Tab Two");
    assert_eq!(shown_in(&harness, "JSON body"), "{ … } 1 item");

    click(&mut harness, "Format");
    assert_eq!(shown_in(&harness, "JSON body"), "{\n  \"two\": 2\n}");
    click(&mut harness, "Fold line 1 of the body");
    show_body(&mut harness, json("[\né]"));
    assert_eq!(shown_in(&harness, "JSON body"), "[\né]");
    show_body(&mut harness, json("{\n\"two\": 2\n}"));
    click(&mut harness, "Fold line 1 of the body");
    click(&mut harness, "Body type");
    click(&mut harness, "Text");
    assert_eq!(shown_in(&harness, "Text body"), "{\n\"two\": 2\n}");
    click(&mut harness, "Body type");
    click(&mut harness, "JSON");
    assert_eq!(shown_in(&harness, "JSON body"), "{\n\"two\": 2\n}");
}

#[test]
fn a_yaml_text_can_be_folded() {
    let mut harness = harness();
    let text = "a:\n  - b\n  - ü\nc: |\n  one\n".to_owned();
    let show = |harness: &mut TestHarness, content_type: &str| {
        let content_type = content_type.to_owned();
        let text = text.clone();
        show_body(harness, Body::Text { text, content_type });
    };
    show(&mut harness, "text/plain");
    assert!(harness.query_by_label("Fold: Text body").is_none());
    show(&mut harness, "application/yaml");
    fold_all(&mut harness, "Text body");
    assert_eq!(
        shown_in(&harness, "Text body"),
        "a: … 2 items\nc: | … 1 line\n"
    );
    click(&mut harness, "Fold: Text body");
    click(&mut harness, "Unfold all");
    assert_eq!(shown_in(&harness, "Text body"), text);
    fold_all(&mut harness, "Text body");
    show(&mut harness, "text/plain");
    assert_eq!(shown_in(&harness, "Text body"), text);
}

#[test]
fn messages_and_variables_of_graphql_can_be_folded() {
    let mut harness = harness();
    let message = |text: &str| Message {
        text: text.into(),
        ..Message::default()
    };
    let messages = ["{\n\"a\": 1\n}", "[\n2\n]", "no\n"].map(message).into();
    show_body(&mut harness, Body::WebSocket { messages });
    click(&mut harness, "Fold line 1 of the body");
    assert_eq!(shown_in(&harness, "Message"), "{ … } 1 item");
    click(&mut harness, "Message 2");
    assert_eq!(shown_in(&harness, "Message"), "[\n2\n]");
    click(&mut harness, "Fold line 1 of the body");
    click(&mut harness, "Remove message");
    assert_eq!(shown_in(&harness, "Message"), "no\n");
    assert!(harness.query_by_label("Fold: Message").is_none());

    show_body(
        &mut harness,
        Body::GraphQl {
            query: "{\n  me\n}".into(),
            variables: "{\n  \"id\": 1\n}".into(),
        },
    );
    click(&mut harness, "Fold line 1 of the body");
    assert_eq!(shown_in(&harness, "GraphQL variables"), "{ … } 1 item");
    assert_eq!(shown_in(&harness, "GraphQL query"), "{\n  me\n}");
}

#[test]
fn damaged_json_is_folded_and_its_problem_stays_marked() {
    let mut harness = harness();
    show_body(&mut harness, Body::Json { text: "x".into() });
    let button = harness.get_by_label("Fold: JSON body");
    assert!(button.accesskit_node().is_disabled());
    let text = "[\n  [\n    1,\n  ],\n  {{id}}\n";
    fill(&mut harness, "JSON body", text);
    harness.get_by_label_contains("Line 4: ");
    let color_of = |harness: &TestHarness, line: usize| {
        let mut numbers = line_numbers(harness, "JSON body").into_iter();
        numbers.find(|(number, ..)| *number == line).unwrap().2
    };
    let usual = color_of(&harness, 1);
    assert_ne!(color_of(&harness, 4), usual);
    assert_eq!(color_of(&harness, 2), usual);
    click(&mut harness, "Fold line 2 of the body");
    assert_ne!(color_of(&harness, 2), usual);
    assert_eq!(color_of(&harness, 5), usual);
}

#[test]
fn folding_all_keeps_the_top_of_a_long_body() {
    let mut harness = harness();
    let item = |id: usize| {
        format!(
            "  {{\n    \"id\": {id},\n    \"long\": \"{}\"\n  }}",
            "x ".repeat(100)
        )
    };
    let items: Vec<_> = (0..120).map(item).collect();
    let text = format!("[\n{}\n]", items.join(",\n"));
    show_body(&mut harness, Body::Json { text: text.clone() });
    harness.get_by_label("JSON body").focus();
    harness.run();
    harness.key_press_modifiers(Modifiers::COMMAND, Key::ArrowUp);
    harness.run();
    for _ in 0..90 {
        harness.key_press(Key::ArrowDown);
        harness.step();
    }
    harness.run();
    let first = |harness: &TestHarness| line_numbers(harness, "JSON body")[0].0;
    let top = first(&harness);
    assert!(top > 10, "{top}");
    fold_all(&mut harness, "JSON body");
    let folded = first(&harness);
    // An item has four lines, and a line that ends at the edge counts too.
    assert!((top - 8..=top + 1).contains(&folded), "{top} {folded}");
    click(&mut harness, "Fold: JSON body");
    click(&mut harness, "Unfold all");
    let opened = first(&harness);
    assert!(folded.abs_diff(opened) <= 1, "{folded} {opened}");
    assert_eq!(value_of(&harness, "JSON body"), text);
}

/// Run with: `cargo test --release --test app -- --ignored --nocapture folded_body`
#[test]
#[ignore = "measures time, needs a release build"]
fn a_large_folded_body_is_not_slower() {
    let frames = |harness: &mut TestHarness, action: &dyn Fn(&mut TestHarness)| {
        let mut frames: Vec<_> = (0..30)
            .map(|_| {
                action(harness);
                let start = Instant::now();
                harness.step();
                start.elapsed()
            })
            .collect();
        frames.sort();
        frames[15]
    };
    let still = |_: &mut TestHarness| {};
    let typing = |harness: &mut TestHarness| harness.event(Event::Text("x".into()));
    for count in [6_000, 20_000] {
        let item = |id: usize| format!("  {{\n    \"id\": {id},\n    \"name\": \"Üser\"\n  }}");
        let items: Vec<_> = (0..count).map(item).collect();
        let text = format!("[\n{}\n]", items.join(",\n"));
        let bytes = text.len();
        let mut harness = harness();
        // Without folding.
        let content_type = "text/plain".to_owned();
        let plain = Body::Text {
            text: text.clone(),
            content_type,
        };
        show_body(&mut harness, plain);
        harness.get_by_label("Text body").focus();
        harness.run();
        let plain = [frames(&mut harness, &still), frames(&mut harness, &typing)];
        show_body(&mut harness, Body::Json { text });
        harness.get_by_label("JSON body").focus();
        harness.run();
        let open = [frames(&mut harness, &still), frames(&mut harness, &typing)];
        fold_all(&mut harness, "JSON body");
        harness.get_by_label("JSON body").focus();
        harness.run();
        let folded = [frames(&mut harness, &still), frames(&mut harness, &typing)];
        println!("{bytes} bytes, still and typing: {plain:?}, {open:?}, folded {folded:?}");
        for (folded, plain) in folded.into_iter().zip(plain) {
            assert!(folded < plain * 2 + Duration::from_millis(16));
        }
    }
}

/// Run with: `cargo test --release --test app -- --ignored --nocapture large_body`
#[test]
#[ignore = "measures time, needs a release build"]
fn a_search_in_a_large_body_stays_usable() {
    let mut harness = harness();
    let lines = (0..).map(|id| format!("  {{ \"id\": {id}, \"name\": \"Üser {id} 日本\" }},\n"));
    let mut text = String::new();
    for line in lines {
        text.push_str(&line);
        if text.len() > 1_000_000 {
            break;
        }
    }
    show_body(&mut harness, Body::Json { text });
    harness.get_by_label("JSON body").focus();
    harness.run();
    let median = |harness: &mut TestHarness, event: fn(&mut TestHarness)| {
        let mut frames: Vec<_> = (0..40)
            .map(|_| {
                event(harness);
                let start = Instant::now();
                harness.step();
                start.elapsed()
            })
            .collect();
        frames.sort();
        frames[frames.len() / 2]
    };
    let nothing = |_: &mut TestHarness| {};
    let typing = |harness: &mut TestHarness| harness.event(Event::Text("x".into()));
    let closed = [median(&mut harness, nothing), median(&mut harness, typing)];

    shortcut(&mut harness, Key::F);
    let start = Instant::now();
    harness.event(Event::Text("üser".into()));
    harness.step();
    let first = start.elapsed();
    harness.get_by_label_contains("of 10000+");
    // Without the release of the key, which would be another frame.
    let next = median(&mut harness, |harness| {
        harness.event(Event::Key {
            key: Key::Enter,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Modifiers::NONE,
        });
    });
    let open = median(&mut harness, nothing);
    harness.get_by_label("JSON body").focus();
    harness.run();
    let open = [open, median(&mut harness, typing)];
    println!("closed {closed:?}, open {open:?}, first search {first:?}, next {next:?}");
    for (closed, open) in closed.into_iter().zip(open) {
        assert!(open < closed + Duration::from_millis(16));
    }
    assert!(next < closed[0] + Duration::from_millis(16));
}

#[test]
fn a_request_is_found_by_its_name() {
    let mut harness = harness();
    create_collection(&mut harness, "Shop");
    for name in ["List orders", "Create order", "Ping"] {
        create_request(&mut harness, "Shop", name);
    }
    shortcut(&mut harness, Key::N);
    shortcut(&mut harness, Key::K);
    harness.event(Event::Text("shop ORDER".into()));
    harness.run();
    assert!(harness.query_all_by_label("List orders").count() > 1);
    harness.key_press(Key::ArrowDown);
    harness.run();
    harness.key_press(Key::Enter);
    harness.run();
    assert!(harness.query_by_label("Find a request").is_none());
    assert_eq!(request(&mut harness).name, "Create order");

    click(&mut harness, "Search requests");
    harness.event(Event::Text("ping".into()));
    harness.run();
    harness.key_press(Key::Enter);
    harness.run();
    assert!(harness.query_by_label("Find a request").is_none());
    assert_eq!(request(&mut harness).name, "Ping");
}

fn height_of_window(harness: &TestHarness, name: &str) -> f32 {
    let rect = harness
        .ctx
        .memory(|memory| memory.area_rect(Id::unique(name)));
    rect.unwrap().height()
}

#[test]
fn the_search_for_requests_keeps_its_size() {
    let mut harness = harness();
    create_collection(&mut harness, "Shop");
    let mut store = collection(&harness, "shop");
    for number in 0..30 {
        let request = Request {
            name: format!("Order {number}"),
            ..Request::default()
        };
        store.create_request(Path::new(""), &request).unwrap();
    }
    harness.event(Event::WindowFocused(true));
    harness.run();

    shortcut(&mut harness, Key::K);
    let height = height_of_window(&harness, "quick-open");
    assert!(height > 440.0, "{height}");
    let assert_same = |harness: &TestHarness| {
        let current = height_of_window(harness, "quick-open");
        assert!((current - height).abs() < 1.0, "{current} after {height}");
    };
    fill(&mut harness, "Find a request", "zzz");
    harness.get_by_label("Nothing found");
    assert_same(&harness);
    fill(&mut harness, "Find a request", "order");
    assert_same(&harness);

    fill(&mut harness, "Find a request", "zzz");
    harness.key_press(Key::Escape);
    harness.run();
    assert!(harness.query_by_label("Find a request").is_none());
    shortcut(&mut harness, Key::K);
    assert_same(&harness);
}

#[test]
fn the_search_for_requests_fits_into_the_smallest_window() {
    let mut harness = harness();
    create_collection(&mut harness, "Shop");
    for _ in 0..4 {
        for name in ["List orders", "Create order", "Ping", "Pong"] {
            create_request(&mut harness, "Shop", name);
        }
    }
    // With a size of 200%, only half of the points are left.
    for size in [vec2(720.0, 420.0), vec2(360.0, 210.0)] {
        harness.set_size(size);
        shortcut(&mut harness, Key::K);
        let id = Id::unique("quick-open");
        let rect = harness.ctx.memory(|memory| memory.area_rect(id)).unwrap();
        let screen = harness.ctx.content_rect();
        assert!(screen.contains_rect(rect), "{rect} in {screen}");
        assert!(rect.height() > size.y / 2.0, "{rect}");
        harness.key_press(Key::Escape);
        harness.run();
    }
}

#[test]
fn the_buttons_above_the_collections_fit() {
    let mut harness = harness();
    // Makes the sidebar as narrow as it can be.
    let edge = harness.get_by_label("Search requests").rect().center().y + 300.0;
    let border = harness.get_by_label("Add").rect().right() + 10.0;
    harness.drag_at(pos2(border, edge));
    harness.run();
    harness.hover_at(pos2(20.0, edge));
    harness.run();
    harness.drop_at(pos2(20.0, edge));
    harness.run();
    let rect = |label| harness.get_by_label(label).rect();
    let row = ["Collections", "Search requests", "Preferences", "Add"].map(rect);
    assert!(
        row[3].right() < border - 10.0,
        "the sidebar is not narrower"
    );
    assert!(
        row.windows(2).all(|pair| pair[0].right() <= pair[1].left()),
        "{row:?}"
    );
}

#[test]
fn the_theme_and_the_size_are_kept() {
    let mut harness = harness();
    click(&mut harness, "Preferences");
    click(&mut harness, "Theme");
    click(&mut harness, "Light");
    harness.key_press(Key::Escape);
    harness.run();
    click(&mut harness, "Preferences");
    click(&mut harness, "Size");
    click(&mut harness, "125%");
    let harness = restart(harness);
    assert!(!harness.ctx.global_style().visuals.dark_mode);
    assert!((harness.ctx.zoom_factor() - 1.25).abs() < 0.01);
}

/// Starts the app again with the server in the place of GitHub, and opens "About…".
fn preferences(harness: &TestHarness) -> serde_json::Value {
    let path = harness.state().dir.path().join("local/preferences.json");
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

/// The size with which the next window is created. The one of the tests does not use it.
fn next_size(harness: &TestHarness) -> Vec2 {
    let dir = harness.state().dir.path().join("local");
    let local = LocalStore::new(&dir, harness.state().keys.clone()).unwrap();
    WindowSize::read(&local).builder().inner_size.unwrap()
}

#[test]
fn the_size_of_the_window_is_kept() {
    let mut harness = harness();
    assert_eq!(next_size(&harness), vec2(1200.0, 760.0));
    harness.set_size(vec2(900.0, 600.0));
    let start = Instant::now();
    while next_size(&harness) != vec2(900.0, 600.0) {
        assert!(start.elapsed() < Duration::from_secs(15), "not saved");
        harness.step();
        std::thread::sleep(Duration::from_millis(10));
    }

    click(&mut harness, "Preferences");
    click(&mut harness, "Size");
    click(&mut harness, "150%");
    harness.set_size(vec2(640.0, 440.0));
    harness.run_steps(5);
    quit(&mut harness);
    assert_eq!(next_size(&harness), vec2(960.0, 660.0));

    let root = harness.input_mut().viewports.get_mut(&ViewportId::ROOT);
    root.unwrap().maximized = Some(true);
    harness.set_size(vec2(1280.0, 720.0));
    harness.run_steps(5);
    quit(&mut harness);
    assert_eq!(next_size(&harness), vec2(960.0, 660.0));
    assert_eq!(preferences(&harness)["window"]["is_maximized"], true);
}

#[test]
fn a_damaged_size_of_the_window_loses_nothing_else() {
    let dir = tempfile::tempdir().unwrap();
    let local = LocalStore::new(&dir.path().join("local"), Arc::<MemoryKeyStore>::default());
    let basics = serde_json::json!({
        "preferences": { "theme": "light", "size": 125, "built_ins": false },
        "window": "large",
        "collections": [],
        "collections_dir": dir.path().join("collections"),
        "closed": [dir.path().join("collections/old")],
    });
    local
        .unwrap()
        .save_plain(PREFERENCES_FILE, &basics)
        .unwrap();

    let mut harness = harness_in(dir);
    assert!(!harness.ctx.global_style().visuals.dark_mode);
    harness.set_size(vec2(800.0, 500.0));
    harness.run_steps(5);
    quit(&mut harness);
    assert_eq!(next_size(&harness), vec2(1000.0, 625.0));
    let saved = preferences(&harness);
    for name in ["preferences", "collections", "collections_dir", "closed"] {
        assert_eq!(saved[name], basics[name], "{name}");
    }
}

#[test]
fn the_size_of_the_window_is_kept_without_the_password() {
    let mut harness = harness();
    create_collection(&mut harness, "Shop");
    set_password(&mut harness);
    let mut harness = restart(harness);
    harness.get_by_label("Quit");
    let before = preferences(&harness);
    assert_eq!(before["collections"].as_array().unwrap().len(), 1);
    harness.set_size(vec2(900.0, 600.0));
    harness.run_steps(5);
    quit(&mut harness);
    assert_eq!(next_size(&harness), vec2(900.0, 600.0));
    assert_eq!(preferences(&harness)["collections"], before["collections"]);
}

fn open_about(harness: &mut TestHarness, server: &MockServer) {
    let state = harness.state_mut();
    state.releases = server.uri();
    state.app = None;
    harness.step();
    wait_for(harness, "Preferences");
    harness.run();
    click(harness, "Preferences");
    click(harness, "About…");
}

fn release(tag: &str) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(serde_json::json!({ "tag_name": tag }))
}

fn requests_to(runtime: &tokio::runtime::Runtime, server: &MockServer) -> usize {
    let requests = runtime.block_on(server.received_requests());
    requests.unwrap().len()
}

#[test]
fn updates_are_looked_for_only_after_a_click() {
    let (runtime, server) = server(release("v999.0.1"));
    let mut harness = harness();
    open_about(&mut harness, &server);
    harness.get_by_label(&format!("Version {}", askpad_core::VERSION));
    std::thread::sleep(Duration::from_millis(200));
    harness.run();
    assert_eq!(requests_to(&runtime, &server), 0);

    click(&mut harness, "Check for updates");
    wait_for(&mut harness, "Version 999.0.1 is available");
    assert_eq!(requests_to(&runtime, &server), 1);
    harness.get_by_label("Version 999.0.1 is available").click();
    harness.step();
    let commands = &harness.output().platform_output.commands;
    let opened = commands.iter().find_map(|command| match command {
        eframe::egui::OutputCommand::OpenUrl(open) => Some(open.url.as_str()),
        _ => None,
    });
    let page = "https://github.com/oloko64/askpad/releases/tag/v999.0.1";
    assert_eq!(opened, Some(page));
}

#[test]
fn the_installed_version_can_be_the_newest() {
    let (_runtime, server) = server(release(&format!("v{}", askpad_core::VERSION)));
    let mut harness = harness();
    open_about(&mut harness, &server);
    click(&mut harness, "Check for updates");
    wait_for(&mut harness, "askpad is up to date.");
}

#[test]
fn a_failed_check_for_updates_can_be_repeated() {
    let (runtime, server) = server(ResponseTemplate::new(429));
    let mut harness = harness();
    open_about(&mut harness, &server);
    click(&mut harness, "Check for updates");
    wait_for(&mut harness, "Try again later");
    assert!(harness.query_by_label("askpad is up to date.").is_none());
    click_when_shown(&mut harness, "Check for updates");
    wait_for(&mut harness, "Try again later");
    assert_eq!(requests_to(&runtime, &server), 2);
}

#[test]
fn a_check_for_updates_ends_with_its_window() {
    let slow = release("v999.0.1").set_delay(Duration::from_millis(300));
    let (_runtime, server) = server(slow);
    let mut harness = harness();
    open_about(&mut harness, &server);
    click(&mut harness, "Check for updates");
    harness.get_by_label("Checking…");
    let button = harness.get_by_label("Check for updates");
    assert!(button.accesskit_node().is_disabled());
    click(&mut harness, "Close");
    std::thread::sleep(Duration::from_millis(500));
    click(&mut harness, "Preferences");
    click(&mut harness, "About…");
    assert!(harness.query_by_label_contains("is available").is_none());
    assert!(harness.query_by_label("Checking…").is_none());
}

/// What a new user does, only with the mouse and the keyboard.
#[test]
fn the_main_flow_works_from_an_empty_app() {
    let reply = serde_json::json!({ "greeting": "hello from the server" });
    let (runtime, server) = server(ResponseTemplate::new(200).set_body_json(reply));
    let mut harness = harness();
    harness.get_by_label_contains("Requests are saved in collections");
    click(&mut harness, "Create a collection");
    fill(&mut harness, "Name", "Shop");
    harness.key_press(Key::Enter);
    harness.run();
    click(&mut harness, "Add");
    click(&mut harness, "New collection…");
    fill(&mut harness, "Name", "Other");
    click(&mut harness, "Create");

    choose(&mut harness, "Shop", "Settings…");
    add_row(&mut harness, "host", &server.uri());
    add_row(&mut harness, "bearer", "from-collection");
    click(&mut harness, "Save");

    create_request(&mut harness, "Shop", "Greeting");
    fill(&mut harness, "URL", "{{host}}/hello");
    click(&mut harness, "Headers");
    add_row(&mut harness, "Authorization", "Bearer {{bearer}}");
    shortcut(&mut harness, Key::S);
    assert_eq!(names(&harness, "shop"), ["Greeting"]);

    shortcut(&mut harness, Key::Enter);
    wait_for(&mut harness, "200 OK");
    harness.get_by_label_contains("hello from the server");

    // The variable of the request wins, also after a restart without saving it.
    click(&mut harness, "Variables");
    add_row(&mut harness, "bearer", "from-request");
    let mut harness = restart(harness);
    harness.run();
    harness.get_by_label("Other");
    assert_eq!(request(&mut harness).variables.len(), 1);
    let store = collection(&harness, "shop");
    let saved = store.request(Path::new("greeting.json")).unwrap();
    assert_eq!(saved.value.variables, []);
    shortcut(&mut harness, Key::Enter);
    wait_for(&mut harness, "200 OK");

    let received = runtime.block_on(server.received_requests()).unwrap();
    let sent: Vec<_> = received
        .iter()
        .map(|request| request.headers["authorization"].to_str().unwrap())
        .collect();
    assert_eq!(sent, ["Bearer from-collection", "Bearer from-request"]);
}

#[test]
fn an_export_warns_before_it_contains_secrets() {
    let mut harness = harness();
    create_collection(&mut harness, "Shop");
    choose(&mut harness, "Shop", "Export…");
    assert!(
        harness
            .query_by_label("Include the values of secrets")
            .is_none()
    );
    harness.get_by_label("Format");
    assert!(harness.query_by_label("Secrets").is_none());
    click(&mut harness, "Cancel");

    choose(&mut harness, "Shop", "Settings…");
    add_row(&mut harness, "token", "abc");
    click(&mut harness, "Save");
    choose(&mut harness, "Shop", "Export…");
    let warning = "Everyone who has the file and this password";
    let height = height_of_window(&harness, "modal");
    harness.get_by_label("Secrets");
    assert!(harness.query_by_label_contains(warning).is_none());
    assert!(is_enabled(&harness, "Choose file…"));
    click(&mut harness, "Include the values of secrets");
    harness.get_by_label_contains(warning);
    assert!(!is_enabled(&harness, "Choose file…"));
    fill(&mut harness, "Password for the file", "12345678");
    fill(&mut harness, "Repeat the password", "12345678");
    assert!(!is_enabled(&harness, "Choose file…"));
    fill(&mut harness, "Password for the file", PASSWORD);
    fill(&mut harness, "Repeat the password", PASSWORD);
    assert!(is_enabled(&harness, "Choose file…"));

    // Postman cannot read an encrypted file, so it never gets secrets.
    click(&mut harness, "For Postman");
    harness.get_by_label("The values of secrets are left out.");
    let checkbox = harness.query_by_label("Include the values of secrets");
    assert!(checkbox.is_none());
    // The window gets smaller again, without a gap above the buttons.
    assert!(height_of_window(&harness, "modal") < height);
    click(&mut harness, "Cancel");
    // The choice is not remembered.
    choose(&mut harness, "Shop", "Export…");
    assert!(harness.query_by_label_contains(warning).is_none());
}

/// Clicks a button that opens a file dialog, which gets this path.
fn click_and_choose(harness: &mut TestHarness, label: &str, path: &Path) {
    let app = harness.state_mut().app.as_mut().unwrap();
    app.answer_dialog_with(path.to_owned());
    click(harness, label);
}

#[test]
fn secrets_are_exported_readable_only_after_a_second_question() {
    let mut harness = harness_with_own_secret();
    choose(&mut harness, "api", "Settings…");
    add_row(&mut harness, "key", "hush-shared");
    click(&mut harness, "Save");
    let warning = "you are responsible for it";
    let outside = tempfile::tempdir().unwrap();
    let target = outside.path().join("api.json");
    let inside = harness.state().dir.path().join("collections/api.json");

    for path in [&inside, &target] {
        choose(&mut harness, "api", "Export…");
        assert!(harness.query_by_label("Not encrypted").is_none());
        click(&mut harness, "Include the values of secrets");
        // Encryption is selected each time.
        harness.get_by_label_contains("Everyone who has the file and this password");
        assert!(harness.query_by_label_contains(warning).is_none());
        assert!(!is_enabled(&harness, "Choose file…"));

        click(&mut harness, "Not encrypted");
        harness.get_by_label_contains(warning);
        assert!(harness.query_by_label("Password for the file").is_none());
        let password_warning = "Everyone who has the file and this password";
        assert!(harness.query_by_label_contains(password_warning).is_none());
        assert!(harness.query_by_label("Choose file…").is_none());
        click(&mut harness, "Continue");
        harness.get_by_label("Export without encryption?");
        harness.get_by_label_contains(warning);
        assert!(!path.exists());
        click_and_choose(&mut harness, "Export without encryption", path);
        harness.run();
    }
    assert!(!inside.exists());
    assert_eq!(files_with(&harness, "hush"), [""; 0]);
    let text = std::fs::read_to_string(&target).unwrap();
    assert!(text.contains("hush-own") && text.contains("hush-shared"));

    harness.state_mut().app.as_mut().unwrap().import(&target);
    harness.run();
    wait_for(&mut harness, "Added 1 request");
    click(&mut harness, "OK");
    assert_eq!(files_with(&harness, "hush"), [""; 0]);
}

#[test]
fn a_readable_export_for_postman_leaves_the_secrets_out() {
    let mut harness = harness_with_own_secret();
    choose(&mut harness, "api", "Export…");
    click(&mut harness, "Include the values of secrets");
    click(&mut harness, "Not encrypted");
    click(&mut harness, "For Postman");
    harness.get_by_label("The values of secrets are left out.");
    let target = harness.state().dir.path().join("api.json");
    click_and_choose(&mut harness, "Choose file…", &target);
    harness.run();
    assert!(target.exists());
    assert_eq!(files_with(&harness, "hush"), [""; 0]);
}

#[test]
fn an_encrypted_export_is_imported_with_its_password() {
    let bundle = Bundle {
        collection: Some(Settings {
            name: "Moved".into(),
            variables: vec![Variable {
                secret: true,
                ..Variable::new("token", "hush-token")
            }],
            ..Settings::default()
        }),
        ..Bundle::default()
    };
    let file = Encrypted::new(&bundle, PASSWORD).unwrap();
    let mut harness = harness();
    import(&mut harness, "moved.json", &file.to_json());
    harness.get_by_label("\"moved.json\" contains secrets and has a password.");
    fill(&mut harness, "Password of the file", "wrong");
    click(&mut harness, "Import");
    wait_for(&mut harness, "The password is wrong");
    fill(&mut harness, "Password of the file", PASSWORD);
    click(&mut harness, "Import");
    wait_for(&mut harness, "Added 0 requests");
    click_when_shown(&mut harness, "OK");
    choose(&mut harness, "Moved", "Settings…");
    click(&mut harness, "Cancel");
    let state = local_state(&harness, "moved");
    assert_eq!(state.values["collection"]["token"], "hush-token");
    assert_eq!(files_with(&harness, "hush"), [""; 0]);
}

#[test]
fn typed_secrets_never_reach_a_file() {
    let mut harness = harness();
    create_collection(&mut harness, "api");
    create_request(&mut harness, "api", "Login");
    click(&mut harness, "Auth");
    request(&mut harness).auth = Auth::Bearer {
        token: "hush-token".into(),
    };
    request(&mut harness).headers = vec![KeyValue::new("X-Api-Key", "hush-key")];
    harness.run();
    shortcut(&mut harness, Key::S);
    wait_for(
        &mut harness,
        "so it is not in the file: {{token}}, {{xApiKey}}",
    );
    let hidden = Auth::Bearer {
        token: "{{token}}".into(),
    };
    assert_eq!(request(&mut harness).auth, hidden);
    let values = |request: &Request| request.variables.iter().map(|v| v.value.clone()).collect();
    let expected = ["hush-token", "hush-key"];
    let current: Vec<_> = values(request(&mut harness));
    assert_eq!(current, expected);
    assert_eq!(files_with(&harness, "hush"), [""; 0]);
    let mut harness = restart(harness);
    let current: Vec<_> = values(request(&mut harness));
    assert_eq!(current, expected);

    // The settings of a collection do the same.
    choose(&mut harness, "api", "Settings…");
    click(&mut harness, "Headers");
    add_row(&mut harness, "X-Secret", "hush-shared");
    click(&mut harness, "Save");
    wait_for(&mut harness, "{{xSecret}}");
    assert_eq!(files_with(&harness, "hush"), [""; 0]);
}

#[test]
fn a_typed_secret_is_not_saved_while_locked() {
    let keys = Arc::new(MemoryKeyStore::default());
    keys.fail(Some(Failure::Missing));
    let mut harness = harness_with_keys(tempfile::tempdir().unwrap(), keys);
    click(&mut harness, "Continue without secrets");
    create_collection(&mut harness, "api");
    create_request(&mut harness, "api", "Login");
    request(&mut harness).auth = Auth::Bearer {
        token: "hush-token".into(),
    };
    harness.run();
    shortcut(&mut harness, Key::S);
    wait_for(&mut harness, "Unlock your secrets first");
    assert_eq!(files_with(&harness, "hush"), [""; 0]);
}

#[test]
fn tabs_are_switched_with_the_keyboard() {
    let mut harness = harness();
    request(&mut harness).name = "First".into();
    shortcut(&mut harness, Key::T);
    request(&mut harness).name = "Second".into();
    harness.key_press_modifiers(Modifiers::CTRL, Key::Tab);
    harness.run();
    assert_eq!(request(&mut harness).name, "First");
    harness.key_press_modifiers(Modifiers::CTRL | Modifiers::SHIFT, Key::Tab);
    harness.run();
    assert_eq!(request(&mut harness).name, "Second");
}

const PASSWORD: &str = "correct horse battery";

fn open_protection(harness: &mut TestHarness) {
    click(harness, "Preferences");
    click(harness, "Protection of secrets…");
}

fn set_password(harness: &mut TestHarness) {
    open_protection(harness);
    click(harness, "Set a password…");
    fill(harness, "New password", PASSWORD);
    fill(harness, "Repeat the new password", PASSWORD);
    click(harness, "Set password");
    wait_for(harness, "askpad now asks for the password");
}

/// Starts the app again in the same folder, without waiting for it to come to rest.
fn unlock(harness: &mut TestHarness, password: &str, expected: &str) {
    fill(harness, "Password", password);
    click(harness, "Unlock");
    wait_for(harness, expected);
}

/// What askpad keeps for a collection outside of its files.
fn local_state(harness: &TestHarness, name: &str) -> askpad_core::state::State {
    let state = harness.state();
    let local = LocalStore::new(&state.dir.path().join("local"), state.keys.clone()).unwrap();
    let local = local.open().unwrap().store;
    let id = collection(harness, name).id();
    local.load(&askpad_core::state::file_name(id)).unwrap()
}

/// Files in the local folder that contain a text.
fn local_files_with(harness: &TestHarness, text: &str) -> Vec<String> {
    let mut found = files_with(harness, text);
    let local = harness.state().dir.path().join("local");
    found.retain(|path| Path::new(path).starts_with(&local));
    found
}

/// All files of askpad that contain a text.
fn files_with(harness: &TestHarness, text: &str) -> Vec<String> {
    fn search(dir: &Path, text: &str, found: &mut Vec<String>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                search(&path, text, found);
            } else if String::from_utf8_lossy(&std::fs::read(&path).unwrap()).contains(text) {
                found.push(path.display().to_string());
            }
        }
    }
    let mut found = Vec::new();
    search(harness.state().dir.path(), text, &mut found);
    found
}

/// A collection with a secret, a cookie and a login token in the history.
/// A server that gives tokens under `/token` and refuses requests to `/refused`.
fn token_server() -> (tokio::runtime::Runtime, MockServer) {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let server = runtime.block_on(async {
        let server = MockServer::start().await;
        let answer = |request: &wiremock::Request| match request.url.path() {
            "/token" => ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "access_token": "hush-access", "token_type": "Bearer", "expires_in": 86_400,
            })),
            "/refused" => ResponseTemplate::new(401),
            _ => ResponseTemplate::new(200),
        };
        let mock = Mock::given(any()).respond_with(answer);
        mock.mount(&server).await;
        server
    });
    (runtime, server)
}

fn count_received(runtime: &tokio::runtime::Runtime, server: &MockServer, path: &str) -> usize {
    let received = runtime.block_on(server.received_requests()).unwrap();
    received.iter().filter(|r| r.url.path() == path).count()
}

#[test]
fn a_token_is_fetched_with_a_send_and_stays_hidden() {
    let (runtime, server) = token_server();
    let mut harness = harness();
    create_collection(&mut harness, "api");
    choose(&mut harness, "api", "Settings…");
    harness.get_all_by_label("Auth").last().unwrap().click();
    harness.run();
    click(&mut harness, "Auth type");
    click(&mut harness, "OAuth 2");
    fill(
        &mut harness,
        "Token address",
        &format!("{}/token", server.uri()),
    );
    fill(&mut harness, "Client ID", "me");
    fill(&mut harness, "Client secret", "hush-client");
    harness.get_by_label_contains("After saving, get the token");
    click(&mut harness, "Save");

    create_request(&mut harness, "api", "Orders");
    request(&mut harness).url = format!("{}/orders", server.uri());
    harness.run();
    click(&mut harness, "Auth");
    harness.get_by_label("No token yet");
    assert_eq!(count_received(&runtime, &server, "/token"), 0);
    click(&mut harness, "Send");
    wait_for(&mut harness, "200 OK");
    wait_for(&mut harness, "The token is valid until");
    let received = runtime.block_on(server.received_requests()).unwrap();
    assert_eq!(received[1].headers["authorization"], "Bearer hush-access");

    assert!(harness.query_by_label_contains("hush-access").is_none());
    click(&mut harness, "Show access token");
    harness.get_by_label_contains("hush-access");
    click(&mut harness, "Code");
    harness.run();
    assert!(
        harness
            .query_by_label_contains("Bearer <access token>")
            .is_some()
    );
    click(&mut harness, "Close");
    shortcut(&mut harness, Key::S);
    assert_eq!(files_with(&harness, "hush"), [""; 0]);

    // The token is still there after a restart, and is not fetched again.
    let mut harness = restart(harness);
    click(&mut harness, "Auth");
    wait_for(&mut harness, "The token is valid until");
    click(&mut harness, "Send");
    wait_for(&mut harness, "200 OK");
    assert_eq!(count_received(&runtime, &server, "/token"), 1);

    // A refused token is not a reason to send again.
    request(&mut harness).url = format!("{}/refused", server.uri());
    harness.run();
    click(&mut harness, "Send");
    wait_for(&mut harness, "The token was refused");
    click(&mut harness, "Request");
    harness.get_by_label("Bearer •••");
    assert!(harness.query_by_label("Bearer hush-access").is_none());
    click(&mut harness, "Show secrets");
    harness.get_by_label("Bearer hush-access");
    assert_eq!(count_received(&runtime, &server, "/token"), 1);
    harness
        .get_all_by_label("Get a new token")
        .next()
        .unwrap()
        .click();
    wait_for(&mut harness, "Got a new token");
    assert_eq!(count_received(&runtime, &server, "/token"), 2);
    assert_eq!(count_received(&runtime, &server, "/refused"), 1);

    click(&mut harness, "Forget token");
    harness.get_by_label("No token yet");
    let mut harness = restart(harness);
    click(&mut harness, "Auth");
    harness.get_by_label("No token yet");
}

#[test]
fn a_login_opens_the_browser_and_can_be_canceled() {
    let mut harness = harness();
    create_collection(&mut harness, "api");
    create_request(&mut harness, "api", "Orders");
    let sent = request(&mut harness);
    sent.url = "http://127.0.0.1:9/orders".into();
    sent.auth = Auth::OAuth2(Box::new(OAuth2 {
        grant: Grant::AuthorizationCode,
        token_url: "https://login.example.com/token".into(),
        authorization_url: "https://login.example.com/authorize".into(),
        client_id: "me".into(),
        redirect_url: "http://127.0.0.1:0/callback".into(),
        ..OAuth2::default()
    }));
    harness.run();
    click(&mut harness, "Auth •");
    // The first server needs no question if the user asks for the token.
    harness.get_by_label("Get token").click();
    let start = Instant::now();
    let opened = loop {
        harness.step();
        let commands = &harness.output().platform_output.commands;
        let opened = commands.iter().find_map(|command| match command {
            eframe::egui::OutputCommand::OpenUrl(open) => Some(open.url.clone()),
            _ => None,
        });
        if let Some(opened) = opened {
            break opened;
        }
        assert!(start.elapsed() < Duration::from_secs(15), "no browser");
        std::thread::sleep(Duration::from_millis(5));
    };
    assert!(opened.starts_with("https://login.example.com/authorize?response_type=code"));
    wait_for(&mut harness, "Copy address");
    click(&mut harness, "Stop waiting");
    harness.get_by_label("Get token");

    // Send never opens the browser by itself.
    click(&mut harness, "Send");
    wait_for(&mut harness, "This request needs a login");
    assert_eq!(harness.get_all_by_label("Get token").count(), 2);
}

#[test]
fn a_login_goes_to_a_new_server_only_after_a_question() {
    let mut harness = harness();
    create_collection(&mut harness, "api");
    create_request(&mut harness, "api", "Orders");
    let sent = request(&mut harness);
    sent.url = "http://127.0.0.1:9/orders".into();
    sent.auth = Auth::OAuth2(Box::new(OAuth2 {
        token_url: "http://login.invalid:8080/token".into(),
        client_secret: "hush".into(),
        ..OAuth2::default()
    }));
    harness.run();
    click(&mut harness, "Auth •");
    for button in ["Send", "Get token"] {
        click(&mut harness, button);
        harness.get_by_label("http://login.invalid:8080");
        harness.get_by_label_contains("is not encrypted");
        click(&mut harness, "Cancel");
    }
    click(&mut harness, "Send");
    click(&mut harness, "Allow this server");
    wait_for(&mut harness, "Could not connect to login.invalid");

    // The answer is remembered, but only for this server.
    let mut harness = restart(harness);
    click(&mut harness, "Send");
    wait_for(&mut harness, "Could not connect to login.invalid");
    let Auth::OAuth2(settings) = &mut request(&mut harness).auth else {
        panic!("other auth");
    };
    settings.token_url = "https://evil.invalid/token".into();
    harness.run();
    click(&mut harness, "Send");
    harness.get_by_label("https://evil.invalid");
}

fn harness_with_secrets(server: &MockServer) -> TestHarness {
    let mut harness = harness();
    create_collection(&mut harness, "api");
    choose(&mut harness, "api", "Settings…");
    add_row(&mut harness, "token", "hush-secret");
    click(&mut harness, "Save");
    create_request(&mut harness, "api", "login");
    let sent = request(&mut harness);
    sent.url = server.uri();
    sent.auth = Auth::Bearer {
        token: "{{token}}".into(),
    };
    harness.run();
    shortcut(&mut harness, Key::S);
    click(&mut harness, "Send");
    wait_for(&mut harness, "200");
    request(&mut harness).url.push_str("/hush-draft");
    harness.run();
    harness
}

#[test]
fn a_password_protects_everything_on_disk() {
    let response = ResponseTemplate::new(200)
        .insert_header("set-cookie", "session=hush-cookie")
        .set_body_string("{\"token\":\"hush-token\"}");
    let (runtime, server) = server(response);
    let mut harness = harness_with_secrets(&server);
    assert_eq!(local_files_with(&harness, "hush"), [""; 0]);
    set_password(&mut harness);
    assert_eq!(local_files_with(&harness, "hush"), [""; 0]);
    click(&mut harness, "Send");
    wait_for(&mut harness, "200");

    let mut harness = restart(harness);
    assert_eq!(local_files_with(&harness, "hush"), [""; 0]);
    assert!(harness.query_by_label("api").is_none());
    unlock(&mut harness, "wrong password", "The password is wrong");
    unlock(&mut harness, PASSWORD, "api");
    assert!(request(&mut harness).url.ends_with("/hush-draft"));
    click(&mut harness, "Send");
    wait_for(&mut harness, "200");
    let requests = runtime.block_on(server.received_requests()).unwrap();
    let last = &requests.last().unwrap().headers;
    assert_eq!(last["authorization"], "Bearer hush-secret");
    assert_eq!(last["cookie"], "session=hush-cookie");

    open_protection(&mut harness);
    click(&mut harness, "Remove password…");
    fill(&mut harness, "Current password", PASSWORD);
    click(&mut harness, "Remove password");
    wait_for(&mut harness, "still encrypted, now with the key store only");
    let harness = restart(harness);
    assert!(harness.query_by_label("api").is_some());
    assert_eq!(local_files_with(&harness, "hush"), [""; 0]);
}

#[test]
fn a_wrong_password_is_not_removed() {
    let mut harness = harness();
    set_password(&mut harness);
    open_protection(&mut harness);
    // The window says how to move secrets to another computer.
    harness.get_by_label_contains("Another computer cannot open them");
    click(&mut harness, "Remove password…");
    fill(&mut harness, "Current password", "wrong password");
    click(&mut harness, "Remove password");
    wait_for(&mut harness, "The password is wrong");
    let harness = restart(harness);
    harness.get_by_label("Unlock your secrets");
}

#[test]
fn without_a_key_store_a_password_is_asked_for() {
    let keys = Arc::new(MemoryKeyStore::default());
    keys.fail(Some(Failure::Missing));
    let mut harness = harness_with_keys(tempfile::tempdir().unwrap(), Arc::clone(&keys));
    harness.get_by_label_contains("This computer has no key store");
    fill(&mut harness, "New password", "12345678");
    fill(&mut harness, "Repeat the new password", "12345678");
    harness.get_by_label_contains("easy to guess");
    assert!(!is_enabled(&harness, "Set password"));
    fill(&mut harness, "New password", PASSWORD);
    fill(&mut harness, "Repeat the new password", PASSWORD);
    click(&mut harness, "Set password");
    wait_for(&mut harness, "Your secrets are encrypted");

    open_protection(&mut harness);
    assert!(!is_enabled(&harness, "Remove password…"));
    harness.get_by_label_contains("nothing else protects your secrets");
    click(&mut harness, "Close");

    // The computer gets a key store later.
    keys.fail(None);
    let mut harness = restart(harness);
    unlock(&mut harness, PASSWORD, "This computer has a key store now");
    open_protection(&mut harness);
    click(&mut harness, "Use the key store too…");
    fill(&mut harness, "Current password", PASSWORD);
    click(&mut harness, "Use the key store");
    wait_for(&mut harness, "The key store now protects your secrets too");
    open_protection(&mut harness);
    assert!(is_enabled(&harness, "Remove password…"));
}

#[test]
fn nothing_is_saved_without_protection() {
    let keys = Arc::new(MemoryKeyStore::default());
    keys.fail(Some(Failure::Missing));
    let mut harness = harness_with_keys(tempfile::tempdir().unwrap(), keys);
    click(&mut harness, "Continue without secrets");
    fill(&mut harness, "URL", "https://a.io/hush");
    let harness = restart(harness);
    harness.get_by_label_contains("This computer has no key store");
    assert_eq!(local_files_with(&harness, "hush"), [""; 0]);
}

#[test]
fn a_locked_key_store_can_be_tried_again() {
    let mut harness = harness();
    fill(&mut harness, "URL", "https://a.io/draft");
    let keys = Arc::clone(&harness.state().keys);
    harness.run();
    let state = harness.state_mut();
    eframe::App::on_exit(state.app.as_mut().unwrap(), None);
    keys.fail(Some(Failure::NoAnswer("it is locked".into())));
    let mut harness = restart(harness);
    wait_for(&mut harness, "it is locked");
    click(&mut harness, "Try again");
    wait_for(&mut harness, "it is locked");
    keys.fail(None);
    click(&mut harness, "Try again");
    wait_for(&mut harness, "Collections");
    assert_eq!(request(&mut harness).url, "https://a.io/draft");
}

#[test]
fn a_lost_key_deletes_nothing_without_a_question() {
    let mut harness = harness();
    create_collection(&mut harness, "api");
    harness.state().keys.clear();
    let mut harness = restart(harness);
    wait_for(&mut harness, "does not have the key");
    assert_eq!(harness.state().keys.ids().len(), 0);
    click(&mut harness, "The key is lost…");
    assert!(!is_enabled(&harness, "Delete the encrypted data"));
    click(&mut harness, "Delete this data permanently");
    click(&mut harness, "Delete the encrypted data");
    wait_for(&mut harness, "api");
    assert_eq!(harness.state().keys.ids().len(), 1);
}

#[test]
fn collections_work_without_the_password() {
    let (runtime, server) = server(ResponseTemplate::new(200).set_body_string("done"));
    let mut harness = harness_with_secrets(&server);
    set_password(&mut harness);
    let mut harness = restart(harness);
    click(&mut harness, "Continue without secrets");
    assert!(harness.query_by_label("Secrets are locked").is_some());

    choose(&mut harness, "api", "Settings…");
    add_row(&mut harness, "host", "example.com");
    click(&mut harness, "Save");
    let variables = collection(&harness, "api").collection().variables.clone();
    assert_eq!(variables.len(), 2);
    assert!(variables[0].secret && variables[0].value.is_empty());

    click(&mut harness, "login");
    click(&mut harness, "Send");
    wait_for(&mut harness, "is locked");
    let sent = runtime.block_on(server.received_requests()).unwrap().len();
    assert_eq!(sent, 1);

    let file = harness.state().dir.path().join("upload.txt");
    std::fs::write(&file, "content").unwrap();
    let open = request(&mut harness);
    open.auth = Auth::None;
    open.body = Body::File {
        path: file.display().to_string(),
        content_type: String::new(),
    };
    harness.run();
    click(&mut harness, "Send");
    wait_for(&mut harness, "sends the file");

    click(&mut harness, "Unlock…");
    unlock(&mut harness, PASSWORD, "Collections");
    assert!(harness.query_by_label("Secrets are locked").is_none());
    let request = request(&mut harness);
    request.body = Body::None;
    request.auth = Auth::Bearer {
        token: "{{token}}".into(),
    };
    harness.run();
    click(&mut harness, "Send");
    wait_for(&mut harness, "200");
    let requests = runtime.block_on(server.received_requests()).unwrap();
    let last = &requests.last().unwrap().headers;
    assert_eq!(last["authorization"], "Bearer hush-secret");
}

/// The variables in the file of a request.
fn variables_on_disk(harness: &TestHarness, path: &str) -> Vec<Variable> {
    let store = collection(harness, "api");
    store
        .request(path.as_ref())
        .unwrap()
        .value
        .variables
        .clone()
}

/// A saved request `one` with a secret of its own.
fn harness_with_own_secret() -> TestHarness {
    let mut harness = harness();
    create_collection(&mut harness, "api");
    create_request(&mut harness, "api", "one");
    click(&mut harness, "Variables");
    add_row(&mut harness, "token", "hush-own");
    harness.get_by_label("🔒");
    shortcut(&mut harness, Key::S);
    harness
}

#[test]
fn variables_of_a_request_are_secret_unless_the_user_shares_them() {
    let (runtime, server) = server(ResponseTemplate::new(200));
    let mut harness = harness_with_own_secret();
    let on_disk = &variables_on_disk(&harness, "one.json")[0];
    assert!(on_disk.secret && on_disk.value.is_empty(), "{on_disk:?}");

    request(&mut harness).url = format!("{}/{{{{token}}}}", server.uri());
    harness.run();
    click(&mut harness, "Send");
    wait_for(&mut harness, "200 OK");
    let received = runtime.block_on(server.received_requests()).unwrap();
    assert_eq!(received[0].url.path(), "/hush-own");

    // The lock moves the value into the file.
    click(&mut harness, "🔒");
    shortcut(&mut harness, Key::S);
    let shared = Variable::new("token", "hush-own");
    assert_eq!(variables_on_disk(&harness, "one.json"), [shared]);
    click(&mut harness, "🔓");
    shortcut(&mut harness, Key::S);
    assert_eq!(variables_on_disk(&harness, "one.json")[0].value, "");
    assert_eq!(request(&mut harness).variables[0].value, "hush-own");
}

#[test]
fn secrets_of_a_request_survive_changes_of_its_file() {
    let mut harness = harness_with_own_secret();
    let value = |harness: &mut TestHarness| request(harness).variables[0].value.clone();

    change_on_disk(&harness, "one.json", "https://theirs");
    harness.event(Event::WindowFocused(true));
    harness.run();
    assert_eq!(request(&mut harness).url, "https://theirs");
    assert_eq!(value(&mut harness), "hush-own");

    choose(&mut harness, "one", "Rename…");
    fill(&mut harness, "Name", "two");
    harness.key_press(Key::Enter);
    harness.run();
    choose(&mut harness, "two", "Duplicate");
    assert_eq!(value(&mut harness), "hush-own");
    choose(&mut harness, "two", "Delete");
    harness.get_by_label("Undo").click();
    harness.run_steps(3);

    let mut harness = restart(harness);
    for name in ["two", "two copy"] {
        click(&mut harness, name);
        assert_eq!(request(&mut harness).name, name);
        assert_eq!(value(&mut harness), "hush-own");
        // Nothing is left to save.
        shortcut(&mut harness, Key::W);
        assert!(harness.query_by_label("Discard changes").is_none());
    }
}

#[test]
fn secrets_of_a_request_return_after_unlocking() {
    let mut harness = harness_with_own_secret();
    set_password(&mut harness);
    assert_eq!(local_files_with(&harness, "hush"), [""; 0]);
    let mut harness = restart(harness);
    click(&mut harness, "Continue without secrets");
    click(&mut harness, "one");
    assert_eq!(request(&mut harness).variables[0].value, "");
    choose(&mut harness, "one", "Delete");
    harness.get_by_label_contains("Unlock your secrets first");
    assert_eq!(names(&harness, "api"), ["one"]);
    fill(&mut harness, "URL", "https://a.io");
    shortcut(&mut harness, Key::S);

    click(&mut harness, "Unlock…");
    unlock(&mut harness, PASSWORD, "Collections");
    let open = request(&mut harness);
    assert_eq!(open.url, "https://a.io");
    assert_eq!(open.variables[0].value, "hush-own");
    shortcut(&mut harness, Key::W);
    assert!(harness.query_by_label("Discard changes").is_none());
}

#[test]
fn a_forgotten_password_keeps_the_collections() {
    let (_runtime, server) = server(ResponseTemplate::new(200));
    let mut harness = harness_with_secrets(&server);
    set_password(&mut harness);
    let mut harness = restart(harness);
    click(&mut harness, "Forgot password…");
    click(&mut harness, "Delete this data permanently");
    click(&mut harness, "Delete the encrypted data");
    wait_for(&mut harness, "api");
    let store = collection(&harness, "api");
    assert!(store.collection().variables[0].secret);
    assert_eq!(store.nodes().len(), 1);
    let harness = restart(harness);
    assert!(harness.query_by_label("api").is_some());
}

#[test]
fn closing_with_locked_drafts_asks_first() {
    let (_runtime, server) = server(ResponseTemplate::new(200));
    let mut harness = harness_with_secrets(&server);
    set_password(&mut harness);
    let mut harness = restart(harness);
    click(&mut harness, "Continue without secrets");
    let close = |harness: &mut TestHarness| {
        let viewport = harness
            .input_mut()
            .viewports
            .get_mut(&ViewportId::ROOT)
            .unwrap();
        viewport.events.push(ViewportEvent::Close);
        harness.step();
        harness.step();
    };
    close(&mut harness);
    assert!(harness.query_by_label("Quit without saving").is_none());

    request(&mut harness).url = "https://example.com".into();
    harness.run();
    close(&mut harness);
    click(&mut harness, "Unlock secrets…");
    unlock(&mut harness, PASSWORD, "Collections");
    let harness = restart(harness);
    assert_eq!(local_files_with(&harness, "example.com"), [""; 0]);
}

#[test]
fn the_folder_decides_which_collections_are_listed() {
    let mut harness = harness();
    let folder = harness.state().dir.path().join("collections");
    for name in ["first", "second"] {
        Store::create(&folder, &Collection::new(name)).unwrap();
    }
    harness.event(Event::WindowFocused(true));
    harness.run();
    harness.get_by_label("first");
    choose(&mut harness, "second", "Close");
    let mut harness = restart(harness);
    harness.get_by_label("first");
    assert!(harness.query_by_label("second").is_none());

    let folder = harness.state().dir.path().join("collections");
    let app = harness.state_mut().app.as_mut().unwrap();
    app.import(&folder.join("second"));
    harness.run();
    let mut harness = restart(harness);
    harness.get_by_label("second");

    let folder = harness.state().dir.path().join("collections");
    std::fs::remove_dir_all(folder.join("first")).unwrap();
    harness.event(Event::WindowFocused(true));
    harness.run();
    assert!(harness.query_by_label("first").is_none());
}

/// The names of these rows from top to bottom.
fn in_order(harness: &TestHarness, names: &[&str]) -> Vec<String> {
    let mut names: Vec<_> = names.iter().map(|name| (*name).to_owned()).collect();
    names.sort_by_key(|name| harness.get_by_label(name).rect().top() as i32);
    names
}

#[test]
fn collections_are_sorted_by_name() {
    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path().join("collections");
    let create = |folder: &Path, name| {
        let store = Store::create(folder, &Collection::new(name)).unwrap();
        store.root().to_owned()
    };
    let zeta = create(&folder, "Zeta");
    let old = [
        zeta.clone(),
        create(&folder, "alpha"),
        create(&folder, "Beta"),
    ];
    let keys = Arc::new(MemoryKeyStore::default());
    let local = LocalStore::new(&dir.path().join("local"), keys).unwrap();
    let basics = serde_json::json!({ "collections_dir": folder, "collections": old });
    local.save_plain(PREFERENCES_FILE, &basics).unwrap();
    let mut harness = harness_in(dir);
    let names = ["Zeta", "Beta", "alpha"];
    assert_eq!(in_order(&harness, &names), ["alpha", "Beta", "Zeta"]);

    // New, opened from another place, and found in the folder.
    create_second(&mut harness);
    let outside = create(&harness.state().dir.path().join("outside"), "Gamma");
    let app = harness.state_mut().app.as_mut().unwrap();
    app.import(&outside);
    create(&folder, "delta");
    focus_window(&mut harness);
    let names = ["second", "Zeta", "Gamma", "delta", "Beta", "alpha"];
    let sorted = ["alpha", "Beta", "delta", "Gamma", "second", "Zeta"];
    assert_eq!(in_order(&harness, &names), sorted);

    // Another program changes a name.
    let mut store = Store::load(&zeta).unwrap();
    store
        .update_collection(|collection| collection.name = "able".into())
        .unwrap();
    focus_window(&mut harness);
    let names = ["second", "alpha", "able"];
    assert_eq!(in_order(&harness, &names), ["able", "alpha", "second"]);

    let harness = restart(harness);
    assert_eq!(in_order(&harness, &names), ["able", "alpha", "second"]);
}

#[test]
fn a_renamed_collection_moves_and_keeps_its_requests() {
    let mut harness = harness();
    create_collection(&mut harness, "alpha");
    create_request(&mut harness, "alpha", "One");
    create_second(&mut harness);
    choose(&mut harness, "alpha", "Rename…");
    fill(&mut harness, "Name", "Zulu");
    click(&mut harness, "Rename");
    let order = in_order(&harness, &["Zulu", "second"]);
    assert_eq!(order, ["second", "Zulu"]);

    // The open request and the menus still belong to the same collection.
    edit(&mut harness, "Tab One", "https://one");
    shortcut(&mut harness, Key::S);
    let url = |harness: &TestHarness| {
        let store = collection(harness, "alpha");
        let one = store.request("one.json".as_ref()).unwrap();
        one.value.url.clone()
    };
    assert_eq!(url(&harness), "https://one");
    create_request(&mut harness, "Zulu", "Two");
    assert_eq!(names(&harness, "alpha"), ["One", "Two"]);
    assert_eq!(names(&harness, "second"), [""; 0]);
    choose(&mut harness, "second", "Close");
    assert!(harness.query_by_label("second").is_none());
    harness.get_by_label("Zulu");
}

fn is_listed(harness: &TestHarness, row: &str) -> bool {
    harness.query_by_role_and_label(Role::Button, row).is_some()
}

#[test]
fn more_than_one_collection_starts_closed() {
    let mut harness = harness();
    create_collection(&mut harness, "api");
    choose(&mut harness, "api", "New folder…");
    fill(&mut harness, "Name", "Users");
    click(&mut harness, "Create");
    create_request(&mut harness, "Users", "Nested");
    create_request(&mut harness, "api", "One");

    // The only one is open, but its folders are not.
    let mut harness = restart(harness);
    assert!(is_listed(&harness, "One") && is_listed(&harness, "Users"));
    assert!(!is_listed(&harness, "Nested"));

    create_second(&mut harness);
    create_request(&mut harness, "second", "Two");
    assert!(is_listed(&harness, "One") && is_listed(&harness, "Two"));

    // Also the one of the active tab is closed.
    let mut harness = restart(harness);
    assert_eq!(request(&mut harness).name, "Two");
    for hidden in ["One", "Users", "Two"] {
        assert!(!is_listed(&harness, hidden), "{hidden}");
    }

    // What the user opens stays open when the files are read again.
    click(&mut harness, "api");
    click(&mut harness, "Users");
    change_on_disk(&harness, "one.json", "https://theirs");
    focus_window(&mut harness);
    assert!(is_listed(&harness, "One") && is_listed(&harness, "Nested"));
    assert!(!is_listed(&harness, "Two"));
}

#[test]
fn a_closed_collection_opens_when_it_is_used() {
    let mut harness = harness();
    create_collection(&mut harness, "api");
    create_request(&mut harness, "api", "One");
    create_second(&mut harness);
    create_request(&mut harness, "second", "Two");

    let mut harness = restart(harness);
    create_request(&mut harness, "api", "New");
    assert!(is_listed(&harness, "One") && is_listed(&harness, "New"));
    assert!(!is_listed(&harness, "Two"));

    shortcut(&mut harness, Key::K);
    harness.event(Event::Text("two".into()));
    harness.run();
    harness.key_press(Key::Enter);
    harness.run();
    assert!(is_listed(&harness, "Two"));

    // One that is in the list already can be opened again.
    let mut harness = restart(harness);
    assert!(!is_listed(&harness, "One"));
    let root = harness.state().dir.path().join("collections/api");
    harness.state_mut().app.as_mut().unwrap().import(&root);
    harness.run();
    assert!(is_listed(&harness, "One") && !is_listed(&harness, "Two"));
}

#[test]
fn a_collection_that_appears_is_closed_if_there_are_others() {
    let mut harness = harness();
    let folder = harness.state().dir.path().join("collections");
    for (collection, request) in [("first", "One"), ("second", "Two")] {
        let mut store = Store::create(&folder, &Collection::new(collection)).unwrap();
        let request = Request {
            name: request.into(),
            ..Request::default()
        };
        store.create_request(Path::new(""), &request).unwrap();
        focus_window(&mut harness);
    }
    assert!(is_listed(&harness, "second"));
    assert!(is_listed(&harness, "One") && !is_listed(&harness, "Two"));
}

#[test]
fn collections_stay_closed_after_unlocking() {
    let (_runtime, server) = server(ResponseTemplate::new(200));
    let mut harness = harness_with_secrets(&server);
    create_second(&mut harness);
    set_password(&mut harness);

    let mut harness = restart(harness);
    unlock(&mut harness, PASSWORD, "Collections");
    assert!(is_listed(&harness, "api") && !is_listed(&harness, "login"));

    let mut harness = restart(harness);
    click(&mut harness, "Continue without secrets");
    assert!(!is_listed(&harness, "login"));
    click(&mut harness, "second");
    harness.get_by_label("No requests yet");
    click(&mut harness, "Unlock…");
    unlock(&mut harness, PASSWORD, "Collections");
    assert!(!is_listed(&harness, "login"));
    harness.get_by_label("No requests yet");
}

#[test]
fn collections_move_to_a_new_folder() {
    let (runtime, server) = server(ResponseTemplate::new(200));
    let mut harness = harness_with_secrets(&server);
    let dir = harness.state().dir.path().to_owned();
    std::fs::create_dir(dir.join("collections/api/.git")).unwrap();
    create_second(&mut harness);

    click(&mut harness, "Preferences");
    click(&mut harness, "Collections folder…");
    fill(&mut harness, "Folder", &dir.display().to_string());
    click(&mut harness, "Use this folder");
    harness.get_by_label_contains("askpad keeps your secrets in this folder");
    fill(
        &mut harness,
        "Folder",
        &dir.join("new/place").display().to_string(),
    );
    harness
        .get_by_role_and_label(Role::CheckBox, "second")
        .click();
    harness.run();
    click(&mut harness, "Use this folder");
    assert!(harness.query_by_label("Use this folder").is_none());

    assert!(dir.join("new/place/api/.git").is_dir());
    assert!(!dir.join("collections/api").exists());
    assert!(dir.join("collections/second").exists());
    assert!(request(&mut harness).url.ends_with("/hush-draft"));
    shortcut(&mut harness, Key::S);
    let store = Store::load(&dir.join("new/place/api")).unwrap();
    let saved = store.request(Path::new("login.json")).unwrap();
    assert!(saved.value.url.ends_with("/hush-draft"));

    let mut harness = restart(harness);
    harness.get_by_label("second");
    click(&mut harness, "Send");
    wait_for(&mut harness, "200");
    let requests = runtime.block_on(server.received_requests()).unwrap();
    let last = &requests.last().unwrap().headers;
    assert_eq!(last["authorization"], "Bearer hush-secret");
}

fn create_second(harness: &mut TestHarness) {
    click(harness, "Add");
    click(harness, "New collection…");
    fill(harness, "Name", "second");
    click(harness, "Create");
}

fn git(folder: &Path, args: &[&str]) -> String {
    let mut command = std::process::Command::new("git");
    let output = command.current_dir(folder).args(args).output().unwrap();
    assert!(output.status.success(), "{args:?}: {output:?}");
    String::from_utf8(output.stdout).unwrap()
}

/// The settings of the person who runs the tests must not matter.
fn set_up_repository(folder: &Path) {
    repository::set_identity(folder, "Test", "test@example.com").unwrap();
    git(folder, &["config", "commit.gpgsign", "false"]);
    git(folder, &["config", "core.hooksPath", "no-hooks"]);
}

/// An app whose folder is connected to an empty remote.
fn connected_harness() -> (TestHarness, PathBuf, PathBuf) {
    let mut harness = harness();
    let dir = harness.state().dir.path().to_owned();
    let (folder, remote) = (dir.join("collections"), dir.join("remote"));
    std::fs::create_dir(&remote).unwrap();
    git(&remote, &["init", "--quiet", "--bare", "-b", "main"]);
    create_collection(&mut harness, "api");
    click_when_shown(&mut harness, "Start Git…");
    let address = remote.display().to_string();
    fill(&mut harness, "Address of the remote (optional)", &address);
    click(&mut harness, "Start");
    wait_for(&mut harness, "Push (2)");
    set_up_repository(&folder);
    (harness, folder, remote)
}

/// Another person with their own copy.
fn other_person(harness: &TestHarness, remote: &Path) -> PathBuf {
    let folder = harness.state().dir.path().join("other");
    repository::start(&folder, Some(&remote.display().to_string())).unwrap();
    set_up_repository(&folder);
    repository::pull(&folder).unwrap();
    folder
}

fn focus_window(harness: &mut TestHarness) {
    harness.event(Event::WindowFocused(true));
    harness.run();
}

fn is_enabled(harness: &TestHarness, label: &str) -> bool {
    !harness.get_by_label(label).accesskit_node().is_disabled()
}

/// Clicks once the button can be used and no longer moves.
fn click_when_shown(harness: &mut TestHarness, text: &str) {
    let start = Instant::now();
    loop {
        wait_for(harness, text);
        harness.run();
        let button = harness.query_by_label_contains(text);
        if button.is_some_and(|button| !button.accesskit_node().is_disabled()) {
            break;
        }
        assert!(start.elapsed() < Duration::from_secs(15), "{text} is off");
    }
    harness.get_by_label_contains(text).click();
    harness.run();
}

fn push_everything(harness: &mut TestHarness) {
    // The button moves when a check in the background ends, and the click can miss it.
    let start = Instant::now();
    while harness.query_by_label("Push your changes").is_none() {
        assert!(start.elapsed() < Duration::from_secs(30), "nothing to push");
        click_when_shown(harness, "Push (");
    }
    click_when_shown(harness, "Push now");
    wait_for(harness, "Pushed your changes");
}

#[test]
fn collections_are_shared_only_on_a_click() {
    let (mut harness, folder, remote) = connected_harness();
    create_request(&mut harness, "api", "Login");
    // askpad itself never writes a token to a file.
    let mut store = Store::load(&folder.join("api")).unwrap();
    let path = Path::new("login.json");
    let mut login = store.request(path).unwrap().value.clone();
    login.auth = Auth::Bearer {
        token: "hush-hush-hush".into(),
    };
    store.save_request(path, &login, true).unwrap();
    focus_window(&mut harness);
    wait_for(&mut harness, "Push (3)");
    assert_eq!(git(&remote, &["branch"]), "");

    click(&mut harness, "Push (3)");
    wait_for(&mut harness, "These values look like secrets");
    harness.get_by_label("Login: Bearer token");
    harness.get_by_label("Push anyway");
    assert!(harness.query_by_label("Push now").is_none());
    click_when_shown(&mut harness, "Open");
    assert_eq!(request(&mut harness).name, "Login");
    request(&mut harness).auth = Auth::Bearer {
        token: "{{token}}".into(),
    };
    harness.run();
    shortcut(&mut harness, Key::S);
    push_everything(&mut harness);
    wait_for(&mut harness, "main");
    assert!(!is_enabled(&harness, "Push"));
    assert!(!is_enabled(&harness, "Pull"));
    let pushed = git(&remote, &["log", "-p", "main"]);
    assert!(pushed.contains("{{token}}") && !pushed.contains("hush"));

    let other = other_person(&harness, &remote);
    let mut store = Store::load(&other.join("api")).unwrap();
    let mut changed = store.request(path).unwrap().value.clone();
    changed.url = "https://changed.example".into();
    store.save_request(path, &changed, false).unwrap();
    repository::push(&other, "Change", &[]).unwrap();
    focus_window(&mut harness);
    assert!(harness.query_by_label("Pull (1)").is_none());
    click(&mut harness, "Check for changes");
    wait_for(&mut harness, "Pull (1)");
    focus_window(&mut harness);
    assert_ne!(request(&mut harness).url, changed.url);
    click(&mut harness, "Pull (1)");
    wait_for(&mut harness, "Pulled the new changes");
    assert_eq!(request(&mut harness).url, changed.url);
}

#[test]
fn a_conflict_turns_off_both_buttons() {
    let (mut harness, folder, remote) = connected_harness();
    push_everything(&mut harness);
    let other = other_person(&harness, &remote);
    let mut store = Store::load(&other.join("api")).unwrap();
    let new = Request {
        name: "From others".into(),
        ..Request::default()
    };
    store.create_request(Path::new(""), &new).unwrap();
    repository::push(&other, "Add", &[]).unwrap();

    create_request(&mut harness, "api", "Own");
    let file = folder.join("api/collection.json");
    let before = std::fs::read_to_string(&file).unwrap();
    wait_for(&mut harness, "Push (2)");
    click(&mut harness, "Check for changes");
    wait_for(&mut harness, "Solve this with a Git tool");
    harness.get_by_label("api/collection.json");
    assert!(!is_enabled(&harness, "Pull (1)"));
    assert!(!is_enabled(&harness, "Push (2)"));
    assert_eq!(std::fs::read_to_string(&file).unwrap(), before);

    git(&folder, &["add", "api"]);
    git(&folder, &["commit", "--quiet", "-m", "Own"]);
    git(&folder, &["merge", "--quiet", "-X", "ours", "origin/main"]);
    focus_window(&mut harness);
    push_everything(&mut harness);
    assert!(
        harness
            .query_by_label_contains("Solve this with a Git tool")
            .is_none()
    );
    harness.get_by_label("From others");
    harness.get_by_label("Own");
}

#[test]
fn a_variable_is_made_secret_before_a_push() {
    let (mut harness, folder, remote) = connected_harness();
    let mut environment = Environment::new("Dev");
    environment.variables = vec![Variable::new("api_key", "hush-hush-hush")];
    let mut store = Store::load(&folder.join("api")).unwrap();
    store.create_environment(&environment).unwrap();
    set_password(&mut harness);
    let mut harness = restart(harness);
    click(&mut harness, "Continue without secrets");
    click_when_shown(&mut harness, "Push (3)");
    wait_for(&mut harness, "Dev: Variable \"api_key\"");
    assert!(!is_enabled(&harness, "Mark as secret"));
    click(&mut harness, "Cancel");
    click(&mut harness, "Unlock…");
    unlock(&mut harness, PASSWORD, "Collections");

    click_when_shown(&mut harness, "Push (3)");
    click_when_shown(&mut harness, "Mark as secret");
    wait_for(&mut harness, "Push now");
    let file = folder.join("api/environments/dev.json");
    assert!(!std::fs::read_to_string(file).unwrap().contains("hush"));
    click(&mut harness, "Push now");
    wait_for(&mut harness, "Pushed your changes");
    assert!(!git(&remote, &["log", "-p", "main"]).contains("hush"));

    // The value is still here, and encrypted.
    assert_eq!(local_files_with(&harness, "hush"), [""; 0]);
    open_protection(&mut harness);
    click(&mut harness, "Remove password…");
    fill(&mut harness, "Current password", PASSWORD);
    click(&mut harness, "Remove password");
    wait_for(&mut harness, "still encrypted, now with the key store only");
    assert_eq!(local_files_with(&harness, "hush"), [""; 0]);
}

const PROXY_PASSWORD: &str = "hush-proxy";
/// Nobody knows this name, so only a proxy can answer.
const BEHIND_PROXY: &str = "http://api.invalid/a";

fn open_proxy(harness: &mut TestHarness) {
    click(harness, "Preferences");
    click(harness, "Proxy…");
}

fn use_own_proxy(harness: &mut TestHarness, address: &str) {
    open_proxy(harness);
    click(harness, "Own proxy");
    fill(harness, "Address", address);
    click(harness, "Use this setting");
}

/// An empty text cannot be pasted.
fn clear(harness: &mut TestHarness, label: &str) {
    fill(harness, label, "x");
    harness.key_press(Key::Backspace);
    harness.run();
    assert_eq!(value_of(harness, label), "");
}

fn value_of(harness: &TestHarness, label: &str) -> String {
    let field = harness
        .get_by(|node| node.label().as_deref() == Some(label) && node.role() != Role::Label)
        .value();
    field.unwrap_or_default()
}

fn proxy_logins(runtime: &tokio::runtime::Runtime, server: &MockServer) -> Vec<Option<String>> {
    let requests = runtime.block_on(server.received_requests()).unwrap();
    let login = |request: &wiremock::Request| {
        let header = request.headers.get("proxy-authorization");
        header.map(|value| value.to_str().unwrap().to_owned())
    };
    requests.iter().map(login).collect()
}

#[test]
fn the_login_of_a_proxy_is_used_but_never_readable() {
    let (runtime, server) = server(ResponseTemplate::new(200));
    let mut harness = harness();
    let address = server.address();
    use_own_proxy(&mut harness, &format!("me:{PROXY_PASSWORD}@{address}"));
    assert!(harness.query_by_label("Use this setting").is_none());
    send_to(&mut harness, BEHIND_PROXY);
    // "me:hush-proxy"
    let login = Some("Basic bWU6aHVzaC1wcm94eQ==".to_owned());
    assert_eq!(proxy_logins(&runtime, &server), vec![login.clone()]);

    let mut harness = restart(harness);
    send_to(&mut harness, BEHIND_PROXY);
    assert_eq!(proxy_logins(&runtime, &server), [login.clone(), login]);
    for text in [PROXY_PASSWORD, "bWU6aHVzaC1wcm94eQ"] {
        assert_eq!(files_with(&harness, text), [""; 0]);
    }

    open_proxy(&mut harness);
    assert_eq!(value_of(&harness, "Address"), format!("http://{address}"));
    assert_eq!(value_of(&harness, "User name"), "me");
    assert!(!value_of(&harness, "Password").contains("hush"));
    click(&mut harness, "Show the password");
    assert_eq!(value_of(&harness, "Password"), PROXY_PASSWORD);
    harness.get_by_label_contains("The login is not encrypted on its way");

    for label in ["User name", "Password"] {
        clear(&mut harness, label);
    }
    click(&mut harness, "Use this setting");
    send_to(&mut harness, BEHIND_PROXY);
    assert_eq!(proxy_logins(&runtime, &server).last(), Some(&None));
    let local = harness.state().dir.path().join("local");
    assert!(!local.join("proxy.enc").exists());
}

#[test]
fn a_locked_login_of_a_proxy_stops_requests() {
    let (runtime, server) = server(ResponseTemplate::new(200));
    let mut harness = harness();
    let address = server.address();
    set_password(&mut harness);
    use_own_proxy(&mut harness, &format!("me:{PROXY_PASSWORD}@{address}"));
    let mut harness = restart(harness);
    click(&mut harness, "Continue without secrets");
    request(&mut harness).url = BEHIND_PROXY.into();
    harness.run();
    click(&mut harness, "Send");
    wait_for(&mut harness, "Unlock your secrets first. The proxy");
    assert_eq!(requests_to(&runtime, &server), 0);
    send_to(&mut harness, &format!("http://{address}/direct"));
    assert_eq!(proxy_logins(&runtime, &server), [None]);

    open_proxy(&mut harness);
    harness.get_by_label_contains("Unlock your secrets first to change");
    clear(&mut harness, "Reached directly");
    click(&mut harness, "Use this setting");
    click(&mut harness, "Unlock…");
    fill(&mut harness, "Password", PASSWORD);
    click(&mut harness, "Unlock");
    let start = Instant::now();
    while harness.query_by_label("Forgot password…").is_some() {
        assert!(start.elapsed() < Duration::from_secs(15), "still locked");
        std::thread::sleep(Duration::from_millis(10));
        harness.step();
    }
    send_to(&mut harness, BEHIND_PROXY);
    let logins = proxy_logins(&runtime, &server);
    assert_eq!(logins.len(), 2);
    assert!(logins[1].is_some());
}

#[test]
fn a_wrong_address_of_a_proxy_is_not_saved() {
    let mut harness = harness();
    use_own_proxy(&mut harness, &format!("ftp://me:{PROXY_PASSWORD}@proxy"));
    harness.get_by_label("Use this setting");
    click(&mut harness, "No proxy");
    click(&mut harness, "Use this setting");
    assert!(harness.query_by_label("Use this setting").is_none());
    open_proxy(&mut harness);
    click(&mut harness, "Own proxy");
    assert_eq!(value_of(&harness, "Address"), "");
    assert_eq!(files_with(&harness, PROXY_PASSWORD), [""; 0]);
}
