use std::{fmt::Write, sync::Arc, time::Instant};

use askpad::viewer::Viewer;
use askpad_core::{
    document::{Document, Syntax},
    filter::Filter,
    locate::location_at,
};
use eframe::egui::{
    Event, Key, Modifiers, MouseWheelSource, MouseWheelUnit, OutputCommand, Pos2, TouchPhase, Vec2,
};
use egui_kittest::Harness;

fn harness(document: Document) -> Harness<'static, Viewer> {
    let mut harness = Harness::builder()
        .with_size([800.0, 600.0])
        .with_step_dt(1.0 / 60.0)
        .allow_missing_glyphs()
        .build_ui_state(
            |ui, viewer: &mut Viewer| {
                viewer.ui(ui);
            },
            Viewer::new(Arc::new(document)),
        );
    harness.run();
    harness
}

fn click(harness: &mut Harness<'static, Viewer>, pos: Pos2) {
    harness.drag_at(pos);
    harness.step();
    harness.drop_at(pos);
    harness.step();
}

fn numbered_lines(count: usize) -> Document {
    let lines: Vec<_> = (1..=count).map(|n| format!("line {n}")).collect();
    Document::new(lines.join("\n"), Syntax::Plain)
}

#[test]
fn drag_selects_across_rows() {
    let mut harness = harness(numbered_lines(50));
    harness.drag_at(Pos2::new(60.0, 5.0));
    harness.step();
    harness.hover_at(Pos2::new(700.0, 40.0));
    harness.step();
    harness.drop_at(Pos2::new(700.0, 40.0));
    harness.step();
    let selected = harness.state().selected_text().unwrap();
    assert!(selected.contains("line 2\n"), "{selected:?}");
}

#[test]
fn a_tiny_view_does_not_crash() {
    let lines = vec!["a long line ".repeat(50); 50].join("\n");
    let mut harness = harness(Document::new(lines, Syntax::Plain));
    for size in [0.0, 1.0, 13.0, 25.0, 40.0, 60.0] {
        for size in [
            Vec2::new(800.0, size),
            Vec2::new(size, 600.0),
            Vec2::splat(size),
        ] {
            harness.set_size(size);
            harness.run();
        }
    }
}

#[test]
fn select_all_and_copy_include_rows_that_are_not_drawn() {
    let mut harness = harness(numbered_lines(5_000));
    click(&mut harness, Pos2::new(100.0, 100.0));
    harness.key_press_modifiers(Modifiers::COMMAND, Key::A);
    harness.step();
    harness.event(Event::Copy);
    harness.step();
    let copied = harness
        .output()
        .platform_output
        .commands
        .iter()
        .find_map(|command| match command {
            OutputCommand::CopyText(text) => Some(text.clone()),
            _ => None,
        })
        .expect("nothing was copied");
    assert!(copied.starts_with("line 1\n"));
    assert!(copied.ends_with("line 5000"));
}

#[test]
fn double_click_selects_a_word() {
    let mut harness = harness(Document::new("some_word here".into(), Syntax::Plain));
    let pos = Pos2::new(70.0, 8.0);
    click(&mut harness, pos);
    click(&mut harness, pos);
    assert_eq!(harness.state().selected_text(), Some("some_word"));
}

#[test]
fn empty_document_is_drawn() {
    let mut harness = harness(Document::new(String::new(), Syntax::Plain));
    click(&mut harness, Pos2::new(100.0, 100.0));
    assert_eq!(harness.state().selected_text(), None);
}

fn large_json(bytes: usize, separator: &str) -> String {
    let mut text = String::from("[");
    for id in 0.. {
        if text.len() > bytes {
            break;
        }
        if id > 0 {
            text.push_str(separator);
        }
        write!(
            text,
            r#"{{"id":{id},"name":"User {id} 日本 é","active":true,"score":{id}.5,"tags":["a","b"]}}"#
        )
        .unwrap();
    }
    text.push(']');
    text
}

/// Run with: `cargo test --release --test viewer -- --ignored --nocapture`
#[test]
#[ignore = "measures time, needs a release build"]
fn large_documents_stay_smooth() {
    let formatted = askpad_core::json::format(&large_json(13_000_000, ",")).unwrap();
    let documents = [
        ("formatted JSON", formatted, true),
        ("one long line", large_json(5_000_000, ","), false),
    ];
    for (name, text, pretty) in documents {
        let size = text.len() as f64 / 1e6;
        let start = Instant::now();
        let document = if pretty {
            Document::pretty(text)
        } else {
            Document::new(text, Syntax::Json)
        };
        let prepared = start.elapsed();
        let rows = document.row_count();
        let mut harness = harness(document);
        harness.hover_at(Pos2::new(400.0, 300.0));
        let mut frames = Vec::new();
        for frame in 0..300 {
            if frame % 50 == 49 {
                harness.key_press(Key::End);
            }
            harness.event(Event::MouseWheel {
                source: MouseWheelSource::Wheel,
                unit: MouseWheelUnit::Point,
                delta: Vec2::new(0.0, -400.0),
                phase: TouchPhase::Move,
                modifiers: Modifiers::NONE,
            });
            let start = Instant::now();
            harness.step();
            frames.push(start.elapsed());
        }
        frames.sort();
        let median = frames[frames.len() / 2];
        let slow = frames[frames.len() * 99 / 100];
        println!(
            "{name}: {size:.0} MB, {rows} rows, prepared in {prepared:?}, frame median {median:?}, 99% {slow:?}"
        );
        assert!(slow.as_millis() < 16, "{name} is too slow: {slow:?}");
    }
}

/// Run with: `cargo test --release --test viewer -- --ignored --nocapture`
#[test]
#[ignore = "measures time, needs a release build"]
fn places_in_large_documents_are_found_quickly() {
    let document = Arc::new(Document::pretty(large_json(50_000_000, ",")));
    let text = document.text();
    let size = text.len() as f64 / 1e6;
    let start = Instant::now();
    let (location, _) = location_at(text, text.len() - 30).unwrap();
    let located = start.elapsed();

    let (sender, woken) = std::sync::mpsc::channel();
    let filter = Filter::new(Arc::clone(&document), move || sender.send(()).unwrap());
    let mut times = Vec::new();
    for path in ["$[*].id", "$[7].name"] {
        let start = Instant::now();
        filter.ask(path.into());
        woken
            .recv_timeout(std::time::Duration::from_secs(30))
            .unwrap();
        assert!(filter.poll().unwrap().result.is_ok());
        times.push(start.elapsed());
    }
    println!("{size:.0} MB: found {location} in {located:?}, filtered in {times:?}");
    // The app does this in the background for large texts.
    assert!(located.as_millis() < 500, "too slow: {located:?}");
}
