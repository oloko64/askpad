use std::time::{Duration, Instant};

use askpad::app::App;
use askpad_core::model::{ApiKeyPlacement, Auth, Body, KeyValue, Part, PartValue};
use eframe::egui::{Event, Key, Modifiers};
use egui_kittest::{Harness, kittest::Queryable};
use wiremock::{Mock, MockServer, ResponseTemplate, matchers::any};

fn harness() -> Harness<'static, Option<App>> {
    let mut harness = Harness::builder()
        .with_size([1200.0, 760.0])
        .allow_missing_glyphs()
        .build_ui_state(
            |ui, app: &mut Option<App>| {
                app.get_or_insert_with(|| App::new(ui.ctx()).unwrap())
                    .ui(ui);
            },
            None,
        );
    harness.run_steps(3);
    harness
}

/// Runs frames until some text is on screen.
fn wait_for(harness: &mut Harness<'static, Option<App>>, text: &str) {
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
    harness.state_mut().as_mut().unwrap().request_mut().url = String::new();
    harness.get_by_label("URL").focus();
    harness.step();
    harness.event(Event::Paste(format!("{}/users?page=2", server.uri())));
    harness.step();
    let request = harness.state_mut().as_mut().unwrap().request_mut();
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

#[test]
fn a_running_request_can_be_canceled() {
    let (_runtime, server) = server(ResponseTemplate::new(200).set_delay(Duration::from_secs(30)));
    let mut harness = harness();
    harness.state_mut().as_mut().unwrap().request_mut().url = server.uri();
    harness.step();
    harness.get_by_label("Send").click();
    wait_for(&mut harness, "Cancel");
    harness.get_by_label("Cancel").click();
    wait_for(&mut harness, "Send the request to see the response");
}

/// `Harness::run` fails if a widget cannot be reached by name.
#[test]
fn every_editor_is_accessible() {
    let mut harness = harness();
    harness.run();
    for section in ["Params", "Headers", "Options"] {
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
        harness.state_mut().as_mut().unwrap().request_mut().auth = auth;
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
        harness.state_mut().as_mut().unwrap().request_mut().body = body;
        harness.run();
    }
}
