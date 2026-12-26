use std::{fmt::Write, sync::Arc, time::Instant};

use askpad::viewer::Viewer;
use askpad_core::{
    document::{Document, Syntax},
    filter::Filter,
    locate::location_at,
};
use eframe::egui::{
    Event, Key, Modifiers, MouseWheelSource, MouseWheelUnit, OutputCommand, Pos2, TextStyle,
    TouchPhase, Vec2, accesskit::Role,
};
use egui_kittest::{
    Harness,
    kittest::{NodeT, Queryable},
};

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

const ORDERS: &str = r#"{"orders":[{"id":1,"tags":["a","b"]},{"id":2}],"none":[],"end":"é"}"#;

/// The text on the screen.
fn shown(harness: &Harness<'static, Viewer>) -> String {
    harness
        .get_by(|node| node.role() == Role::Label)
        .accesskit_node()
        .value()
        .unwrap()
}

fn press(harness: &mut Harness<'static, Viewer>, name: &str) {
    harness.get_by_label(name).click();
    harness.run();
}

/// The left half of a character on the screen.
fn point(harness: &Harness<'static, Viewer>, row: usize, column: usize) -> Pos2 {
    let first = harness.get_by_label("Fold line 1").rect();
    let font = TextStyle::Monospace.resolve(&harness.ctx.global_style());
    let char_width = harness.ctx.fonts_mut(|fonts| fonts.glyph_width(&font, '0'));
    first.right_center()
        + Vec2::new(
            (column as f32 + 0.3) * char_width,
            row as f32 * first.height(),
        )
}

#[test]
fn an_arrow_folds_and_opens_a_part() {
    let mut harness = harness(Document::pretty(ORDERS.into()));
    let open = shown(&harness);
    let place = harness.get_by_label("Fold line 1").rect();
    press(&mut harness, "Fold line 3");
    press(&mut harness, "Fold line 2");
    assert_eq!(
        shown(&harness),
        "{\n  \"orders\": [ … ] 2 items\n  \"none\": [],\n  \"end\": \"é\"\n}"
    );
    assert!(harness.query_by_label("Fold line 14").is_none());
    assert_eq!(harness.get_by_label("Fold line 1").rect(), place);

    // The part inside is still folded.
    press(&mut harness, "Unfold line 2");
    assert!(shown(&harness).contains("[\n    { … } 2 items\n    {\n      \"id\": 2"));
    press(&mut harness, "Unfold line 3");
    assert_eq!(shown(&harness), open);
    assert_eq!(harness.state().selected_text(), None);

    // The keyboard works too.
    harness.get_by_label("Fold line 2").focus();
    harness.run();
    harness.key_press(Key::Space);
    harness.run();
    harness.get_by_label("Unfold line 2");
}

#[test]
fn a_selection_over_a_folded_part_has_the_whole_text() {
    let mut harness = harness(Document::pretty(ORDERS.into()));
    let text = harness.state().document().text().to_owned();
    press(&mut harness, "Fold line 2");
    let drag = |harness: &mut Harness<'static, Viewer>, from: Pos2, to: Pos2| {
        harness.drag_at(from);
        harness.step();
        harness.hover_at(to);
        harness.step();
        harness.drop_at(to);
        harness.run();
        harness.state().selected_text().unwrap().to_owned()
    };
    let (start, end) = (point(&harness, 0, 0), point(&harness, 4, 20));
    assert_eq!(drag(&mut harness, start, end), text);
    harness.event(Event::Copy);
    harness.step();
    let commands = &harness.output().platform_output.commands;
    assert!(
        commands
            .iter()
            .any(|command| matches!(command, OutputCommand::CopyText(copied) if *copied == text))
    );

    // It ends behind the summary, and then before the first bracket.
    let orders = text.find("\"orders\"").unwrap();
    let hidden_end = text.find("  ],").unwrap() + 4;
    let (name, summary) = (point(&harness, 1, 2), point(&harness, 1, 30));
    assert_eq!(
        drag(&mut harness, name, summary),
        text[orders..hidden_end].trim_start()
    );
    let bracket = point(&harness, 1, 12);
    assert_eq!(drag(&mut harness, name, bracket), "\"orders\": ");
}

#[test]
fn a_click_in_a_folded_text_leads_to_its_value() {
    let mut harness = harness(Document::pretty(ORDERS.into()));
    let path = |harness: &Harness<'static, Viewer>| {
        let viewer = harness.state();
        let place = viewer.place().unwrap();
        let (location, _) = location_at(viewer.document().text(), place).unwrap();
        location.to_string()
    };
    press(&mut harness, "Fold line 3");
    for (row, column, expected) in [
        (1, 5, "$.orders"),
        (2, 4, "$.orders[0]"),
        (2, 15, "$.orders[0]"),
        (4, 13, "$.orders[1].id"),
        (8, 10, "$.end"),
    ] {
        let pos = point(&harness, row, column);
        click(&mut harness, pos);
        assert_eq!(path(&harness), expected, "row {row}");
    }
    press(&mut harness, "Fold line 2");
    let summary = point(&harness, 1, 24);
    click(&mut harness, summary);
    assert_eq!(path(&harness), "$.orders");
    let end = point(&harness, 3, 10);
    click(&mut harness, end);
    assert_eq!(path(&harness), "$.end");
}

#[test]
fn a_search_opens_the_part_with_the_match() {
    let mut harness = harness(Document::pretty(ORDERS.into()));
    harness.state_mut().fold_all();
    harness.run();
    harness.state_mut().find("\"b\"");
    harness.run();
    let text = shown(&harness);
    assert!(text.contains("\"tags\": [\n        \"a\",\n        \"b\"\n"));
    // Only the way to the match is open.
    assert!(text.contains("    { … } 1 item\n"), "{text}");
    assert_eq!(harness.state().position(), "1 of 1");

    // A match in the row that stays does not open it.
    harness.state_mut().fold_all();
    harness.state_mut().find("orders");
    harness.run();
    assert!(shown(&harness).contains("\"orders\": [ … ] 2 items"));
}

#[test]
fn folding_all_keeps_the_place_in_a_long_text() {
    let mut harness = harness(Document::pretty(large_json(100_000, ",")));
    let rows = harness.state().document().row_count();
    harness.state_mut().find("User 300 ");
    harness.run();
    assert!(shown(&harness).contains("\"User 300 "));
    harness.state_mut().fold_all();
    harness.run();
    let text = shown(&harness);
    assert!(
        !text.contains("User") && text.contains("\n  { … } 5 items"),
        "{text}"
    );
    harness.state_mut().unfold_all();
    harness.run();
    assert!(shown(&harness).contains("\"User 300 "));

    // The end of a folded text can be reached, and its numbers are those of the whole text.
    harness.state_mut().fold_all();
    harness.run();
    click(&mut harness, Pos2::new(300.0, 300.0));
    harness.key_press(Key::End);
    harness.run();
    assert!(shown(&harness).ends_with("} 5 items\n]"));
    harness.get_by_label(&format!("Unfold line {}", rows - 10));
    harness.key_press(Key::Home);
    harness.run();
    assert!(shown(&harness).starts_with("[\n  { … } 5 items\n"));
}

#[test]
fn the_wheel_also_scrolls_over_an_arrow() {
    let mut harness = harness(Document::pretty(large_json(100_000, ",")));
    let arrow = harness.get_by_label("Fold line 2").rect().center();
    harness.hover_at(arrow);
    harness.run();
    harness.event(Event::MouseWheel {
        source: MouseWheelSource::Wheel,
        unit: MouseWheelUnit::Point,
        delta: Vec2::new(0.0, -400.0),
        phase: TouchPhase::Move,
        modifiers: Modifiers::NONE,
    });
    harness.run_steps(30);
    assert!(harness.query_by_label("Fold line 2").is_none());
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
fn large_documents_with_folded_parts_stay_smooth() {
    let text = askpad_core::json::format(&large_json(13_000_000, ",")).unwrap();
    let size = text.len() as f64 / 1e6;
    let time = |action: &mut dyn FnMut()| {
        let start = Instant::now();
        action();
        start.elapsed()
    };
    let mut copy = Some(text.clone());
    let plain = time(&mut || drop(Document::new(copy.take().unwrap(), Syntax::Json)));
    let mut text = Some(text);
    let mut document = None;
    let foldable = time(&mut || {
        document = Some(Document::foldable(text.take().unwrap(), Syntax::Json));
    });
    let document = document.unwrap();
    let (rows, parts) = (document.row_count(), document.parts().len());
    let memory = std::mem::size_of_val(document.parts()) as f64 / 1e6;
    println!(
        "{size:.0} MB, {rows} rows, {parts} parts in {memory:.1} MB, prepared in {foldable:?}, \
         without parts {plain:?}"
    );

    let mut harness = harness(document);
    harness.state_mut().find("\"id\"");
    harness.run();
    let folded = time(&mut || harness.state_mut().fold_all());
    let first_frame = time(&mut || harness.step());
    let opened = time(&mut || {
        harness.state_mut().step(false);
        harness.step();
    });
    println!("folded all in {folded:?}, next frame {first_frame:?}, match opened in {opened:?}");
    harness.hover_at(Pos2::new(400.0, 300.0));
    let mut frames = Vec::new();
    for frame in 0..300 {
        match frame % 50 {
            10 => harness
                .get_all_by_label_contains("Unfold line")
                .next()
                .unwrap()
                .click(),
            49 => harness.key_press(Key::End),
            _ => {}
        }
        harness.event(Event::MouseWheel {
            source: MouseWheelSource::Wheel,
            unit: MouseWheelUnit::Point,
            delta: Vec2::new(0.0, if frame < 150 { 400.0 } else { -400.0 }),
            phase: TouchPhase::Move,
            modifiers: Modifiers::NONE,
        });
        frames.push(time(&mut || harness.step()));
    }
    frames.sort();
    let (median, slow) = (frames[frames.len() / 2], frames[frames.len() * 99 / 100]);
    let slowest = frames[frames.len() - 1];
    println!("frame median {median:?}, 99% {slow:?}, slowest {slowest:?}");
    for (name, time) in [("folding", folded), ("a match", opened), ("a frame", slow)] {
        assert!(time.as_millis() < 16, "{name} is too slow: {time:?}");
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
