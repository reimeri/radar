use super::*;
use iced::advanced::{
    clipboard,
    widget::{Operation, operation::scrollable::snap_to},
};
use iced::futures::StreamExt;
use iced_runtime::{UserInterface, user_interface::Cache};

fn fixture(source: &str) -> App {
    let mut app = app();
    let mut session = Session::new(app.smoke_dir.clone().unwrap(), &app.catalog.settings);
    session
        .entries
        .push(Entry::new(EntryKind::Reply { final_at: None }, source));
    app.selected = Some(session.id.clone());
    app.current_session = Some(snapshot(session));
    app.rebuild_transcript();
    app.auto_scroll = false;
    app
}

#[derive(Default)]
struct Viewport {
    bounds: iced::Rectangle,
    dy: f32,
}
impl Operation for Viewport {
    fn traverse(&mut self, visit: &mut dyn FnMut(&mut dyn Operation)) {
        visit(self);
    }
    fn scrollable(
        &mut self,
        id: Option<&iced::advanced::widget::Id>,
        bounds: iced::Rectangle,
        _: iced::Rectangle,
        translation: iced::Vector,
        _: &mut dyn iced::advanced::widget::operation::Scrollable,
    ) {
        if id == Some(&"chat".into()) {
            self.bounds = bounds;
            self.dy = translation.y;
        }
    }
}

#[derive(Default)]
struct Horizontal {
    ranges: Vec<(iced::Rectangle, f32)>,
    seek: Option<f32>,
}
impl Operation for Horizontal {
    fn traverse(&mut self, visit: &mut dyn FnMut(&mut dyn Operation)) {
        visit(self)
    }
    fn scrollable(
        &mut self,
        _: Option<&iced::advanced::widget::Id>,
        bounds: iced::Rectangle,
        content: iced::Rectangle,
        t: iced::Vector,
        state: &mut dyn iced::advanced::widget::operation::Scrollable,
    ) {
        if content.width > bounds.width {
            self.ranges.push((bounds, t.x));
            if let Some(x) = self.seek {
                state.snap_to(scrollable::RelativeOffset {
                    x: Some(x),
                    y: None,
                });
            }
        }
    }
}

async fn settle(
    app: &mut App,
    renderer: &mut iced::Renderer,
    cache: &mut Cache,
    size: Size,
    jump: Option<f32>,
) {
    let mut ops: Vec<Box<dyn Operation>> = Vec::new();
    if let Some(y) = jump {
        ops.push(Box::new(snap_to(
            "chat".into(),
            scrollable::RelativeOffset {
                x: None,
                y: Some(y),
            },
        )));
    }
    for _ in 0..20 {
        let mut ui = UserInterface::build(app.center(), size, std::mem::take(cache), renderer);
        for mut op in ops.drain(..) {
            ui.operate(renderer, op.as_mut());
        }
        let mut messages = vec![];
        ui.update(
            &[iced::Event::Window(window::Event::RedrawRequested(
                iced::time::Instant::now(),
            ))],
            mouse::Cursor::Unavailable,
            renderer,
            &mut clipboard::Null,
            &mut messages,
        );
        *cache = ui.into_cache();
        let mut geometry_changed = false;
        for message in messages {
            if !matches!(
                message,
                Message::RowGeometry(..)
                    | Message::RowSize(..)
                    | Message::Scroll(..)
                    | Message::Find(find::Action::Located { .. })
            ) {
                continue;
            }
            geometry_changed = true;
            if let Some(mut stream) = iced_runtime::task::into_stream(app.update_inner(message)) {
                while let Some(action) = stream.next().await {
                    if let iced_runtime::Action::Widget(op) = action {
                        ops.push(op);
                    }
                }
            }
        }
        if !geometry_changed {
            return;
        }
    }
    panic!("transcript geometry did not settle");
}

#[tokio::test]
async fn opening_at_bottom_mounts_rendered_markdown_not_an_offset_into_its_source() {
    let url = format!("https://example.org/{}", "segment/".repeat(200));
    let source: String = (0..128).map(|i| format!("[Item {i}]({url})\n\n")).collect();
    let mut app = fixture(&source);
    app.auto_scroll = true;
    app.transcript.end();
    app.prepare_visible();
    let rendered = chat_text(&app);
    assert!(rendered.contains("Item 127") && rendered.contains("Item 124"));
    assert!(!rendered.contains("Item 0"));
}

#[tokio::test]
async fn a_single_fence_windows_its_lines_but_copies_the_whole_selection() {
    let mut lines: Vec<_> = (0..2000).map(|i| format!("let line_{i} = {i};")).collect();
    lines[12] = "one very wide code line ".repeat(120);
    lines[23] = "/* a Unicode comment: 界".into();
    lines[1996] = "let token = 7;".into();
    lines[1997] = "*/".into();
    lines[1998] = lines[1996].clone();
    let code = lines.join("\n");
    let mut app = fixture(&format!("```rust\n{code}\n```"));
    app.auto_scroll = true;
    app.transcript.end();
    app.prepare_visible();
    let mut cache = Cache::new();
    let mut renderer = header_renderer();
    let size = Size::new(700., 540.);
    let mut top = None;
    for jump in [0., 1., 0.] {
        settle(&mut app, &mut renderer, &mut cache, size, Some(jump)).await;
        let mut work = Task::batch(app.tasks.drain(..));
        while let Some(mut stream) = iced_runtime::task::into_stream(work) {
            work = Task::none();
            while let Some(action) = stream.next().await {
                if let iced_runtime::Action::Output(message @ Message::CodeHighlight(_)) = action {
                    work = app.update_inner(message);
                }
            }
        }
        let visible_line = if jump == 0. { 0 } else { lines.len() - 1 };
        let fences = &app.markdown.values().next().unwrap().fences;
        assert!(fences.line(0, visible_line).is_some());
        if jump == 1. {
            assert_ne!(
                fences.line(0, 1996).unwrap()[0].color,
                fences.line(0, 1998).unwrap()[0].color
            );
        }
        let mut ui = UserInterface::build(
            app.center(),
            size,
            std::mem::take(&mut cache),
            &mut renderer,
        );
        let mut horizontal = Horizontal::default();
        ui.operate(&renderer, &mut horizontal);
        if top.is_some() {
            assert!(
                horizontal.ranges.iter().any(|(_, dx)| *dx > 0.),
                "lost horizontal position while moving vertically"
            );
        }
        horizontal.seek = Some(0.);
        ui.operate(&renderer, &mut horizontal);
        let mut labels = UiBounds::default();
        let mut viewport = Viewport::default();
        ui.operate(&renderer, &mut labels);
        ui.operate(&renderer, &mut viewport);
        let (want, absent) = if jump == 0. { (0, 1999) } else { (1999, 0) };
        let row = labels.label(&lines[want]);
        assert!(!labels.labels.iter().any(|(s, _)| s == &lines[absent]));
        let point = iced::Point::new(row.x + 0.2, row.center_y() - viewport.dy);
        assert!(
            viewport.bounds.contains(point),
            "expected line {want} in viewport"
        );
        click_at(&mut ui, &mut renderer, point);
        let hit = app.chat_selection.borrow().anchor.unwrap();
        assert_eq!((hit.block, hit.byte), (want, 0));
        horizontal.seek = Some(1.);
        ui.operate(&renderer, &mut horizontal);
        cache = ui.into_cache();
        if jump == 1. {
            {
                let mut selection = app.chat_selection.borrow_mut();
                selection.anchor = top;
                selection.focus = Some(hit);
            }
            assert_eq!(
                copied_text(app.update_inner(Message::CopySelection)).await,
                code.strip_suffix(lines.last().unwrap()).unwrap()
            );
        } else {
            top = Some(hit);
        }
    }
}

#[tokio::test]
async fn prompt_and_gallery_disclosures_keep_their_own_content_in_view() {
    let mut app = fixture(&"Previous findings.  \n".repeat(45));
    let image = radar_core::media::MediaStore::new(app.smoke_dir.as_ref().unwrap().join("images"))
        .image(include_bytes!("../../fixtures/media.png"))
        .unwrap();
    let session = Arc::make_mut(&mut app.current_session.as_mut().unwrap().session);
    let source: String = (0..180)
        .map(|i| format!("Paragraph {i}: Review the changes to the navigation bar.\n"))
        .collect();
    session.accept(UserMessage {
        text: source,
        attachments: vec![radar_core::chat_attachment::ChatAttachment::Image(image); 36],
        ..Default::default()
    });
    let id = session.entries[1].id.clone();
    session.entries.push(Entry::new(
        EntryKind::Reply { final_at: None },
        "Short reply",
    ));
    app.rebuild_transcript();
    let mut renderer = header_renderer();
    let mut cache = Cache::new();
    let size = Size::new(900., 700.);
    for message in [Message::JumpToLatest, Message::TogglePrompt(id.clone())] {
        drive_messages(&mut app, &mut renderer, &mut cache, size, vec![message]).await;
        settle(&mut app, &mut renderer, &mut cache, size, None).await;
    }

    let mut ui = UserInterface::build(app.center(), size, cache, &mut renderer);
    let mut viewport = Viewport::default();
    let mut labels = UiBounds::default();
    ui.operate(&renderer, &mut viewport);
    ui.operate(&renderer, &mut labels);
    for i in [0, crate::message_window::PROMPT_PREVIEW_LINES] {
        let line = format!("Paragraph {i}: Review the changes to the navigation bar.");
        assert!(
            viewport
                .bounds
                .contains(labels.label(&line).center() - iced::Vector::new(0., viewport.dy))
        );
    }

    cache = ui.into_cache();
    for message in [Message::JumpToLatest, Message::ToggleGallery(id.clone())] {
        drive_messages(&mut app, &mut renderer, &mut cache, size, vec![message]).await;
        settle(&mut app, &mut renderer, &mut cache, size, None).await;
    }
    let session = Arc::make_mut(&mut app.current_session.as_mut().unwrap().session);
    session.entries.push(Entry::new(
        EntryKind::Reply { final_at: None },
        "More findings.  \n".repeat(50),
    ));
    app.append_transcript();
    let tail = app.transcript.prefix(2) - app.transcript.viewport / 2.;
    move_to(&app, &mut renderer, &mut cache, size, tail);
    settle(&mut app, &mut renderer, &mut cache, size, None).await;
    drive_messages(
        &mut app,
        &mut renderer,
        &mut cache,
        size,
        vec![Message::ToggleGallery(id)],
    )
    .await;
    settle(&mut app, &mut renderer, &mut cache, size, None).await;
    let mut ui = UserInterface::build(app.center(), size, cache, &mut renderer);
    let mut viewport = Viewport::default();
    let mut labels = UiBounds::default();
    ui.operate(&renderer, &mut viewport);
    ui.operate(&renderer, &mut labels);
    let last = labels.label("Paragraph 179: Review the changes to the navigation bar.");
    assert!(
        viewport
            .bounds
            .contains(last.center() - iced::Vector::new(0., viewport.dy))
    );
}

#[tokio::test]
async fn folded_prompt_expands_and_finds_and_copies_across_unmounted_text() {
    let mut paragraph = String::new();
    for i in 0..400 {
        if i == 110 {
            paragraph.push_str("ASCII predecessor\r\nMiddleNEEDLE here\r\ncafé following\n");
        }
        paragraph.push_str(&format!(
            "line {i}: **literal** café λ and a varying amount of text.{}\n",
            " More.".repeat(i % 7)
        ));
    }
    let paragraph = paragraph.trim_end();
    let source = format!("Prompt start\n\n{paragraph}\n\nPrompt end");
    let mut app = app();
    let mut session = Session::new(app.smoke_dir.clone().unwrap(), &app.catalog.settings);
    session.accept(source.clone().into());
    session.entries.push(Entry::new(
        EntryKind::Reply { final_at: None },
        "Short reply",
    ));
    for i in 0..3 {
        session.entries.push(Entry::new(
            EntryKind::Reply { final_at: None },
            format!("Follow-up {i}\n\n{}", "More findings.\n\n".repeat(16)),
        ));
    }
    let id = session.entries[0].id.clone();
    app.harness
        .as_ref()
        .unwrap()
        .store
        .save_session(&session)
        .unwrap();
    let size = Size::new(680., 510.);
    let mut renderer = header_renderer();
    let mut cache = Cache::new();
    dispatch(&mut app, Message::Select(session.id)).await;
    drive_messages(
        &mut app,
        &mut renderer,
        &mut cache,
        size,
        vec![Message::JumpToPrompt(id.clone())],
    )
    .await;

    let initial = chat_text(&app);
    assert!(initial.contains("Prompt start") && initial.contains("Short reply"));
    assert!(!initial.contains("Prompt end") && !initial.contains("MiddleNEEDLE"));

    dispatch(&mut app, Message::TogglePrompt(id.clone())).await;
    settle(&mut app, &mut renderer, &mut cache, size, None).await;
    let tail = app.transcript.prefix(1) - app.transcript.viewport / 2.;
    move_to(&app, &mut renderer, &mut cache, size, tail);
    settle(&mut app, &mut renderer, &mut cache, size, None).await;
    assert!(chat_text(&app).contains("Prompt end"));

    drive_messages(
        &mut app,
        &mut renderer,
        &mut cache,
        size,
        vec![Message::TogglePrompt(id)],
    )
    .await;
    settle(&mut app, &mut renderer, &mut cache, size, None).await;
    let mut ui = UserInterface::build(app.center(), size, cache, &mut renderer);
    let mut viewport = Viewport::default();
    let mut labels = UiBounds::default();
    ui.operate(&renderer, &mut viewport);
    ui.operate(&renderer, &mut labels);
    assert!(
        viewport
            .bounds
            .contains(labels.label("Prompt start").center() - iced::Vector::new(0., viewport.dy))
    );
    assert!(!labels.labels.iter().any(|(s, _)| s.contains("Prompt end")));
    cache = ui.into_cache();
    dispatch(&mut app, Message::Find(find::Action::Open)).await;
    dispatch(
        &mut app,
        Message::Find(find::Action::Query("MiddleNEEDLE".into())),
    )
    .await;
    settle(&mut app, &mut renderer, &mut cache, size, None).await;
    let mut ui = UserInterface::build(app.center(), size, cache, &mut renderer);
    let mut viewport = Viewport::default();
    ui.operate(&renderer, &mut viewport);
    let mut labels = UiBounds::default();
    ui.operate(&renderer, &mut labels);
    let before = labels.label("ASCII predecessor");
    let hit_line = labels.label("MiddleNEEDLE here");
    let after = labels.label("café following");
    assert!(before.y < hit_line.y && hit_line.y < after.y);
    let point = iced::Point::new(hit_line.x + 4., hit_line.center_y() - viewport.dy);
    assert!(viewport.bounds.contains(point));
    click_at(&mut ui, &mut renderer, point);
    let byte = app.chat_selection.borrow().anchor.unwrap().byte;
    let start = source.find("MiddleNEEDLE").unwrap();
    assert!(
        (start..start + "MiddleNEEDLE".len()).contains(&byte),
        "clicked byte {byte}, expected hit at {start}"
    );
    click_at(&mut ui, &mut renderer, point);
    click_at(&mut ui, &mut renderer, point);
    drop(ui);
    assert_eq!(
        copied_text(app.update_inner(Message::CopySelection)).await,
        paragraph
    );
}

#[tokio::test]
async fn large_reply_reaches_tail_and_copies_across_unmounted_mixed_blocks() {
    let mut source = String::from(
        "First\n\n> quoted\n\n- café\n- two\n\n---\n\n```rs\nline1\nline2\n```\n\n| H | I |\n|---|---|\n| C | D |\n\n",
    );
    let mut expected =
        String::from("First\n\nquoted\n\ncafé\n\ntwo\n\nline1\nline2\n\nH\n\nI\n\nC\n\nD");
    let count = 300;
    for i in 0..count {
        let wrap = if i >= count - 32 {
            " wraps at the narrow width".repeat(18)
        } else {
            String::new()
        };
        source.push_str(&format!("**Item {i}**{wrap}\n\n"));
        expected.push_str(&format!("\n\nItem {i}{wrap}"));
    }
    source.push_str("# Tail marker");
    let mut app = fixture(&source);
    app.prepare_visible();
    let mut renderer = header_renderer();
    let mut cache = Cache::new();
    let mut top = None;
    for (location, width) in [(0., 720.), (0.52, 720.), (0.52, 530.), (1., 530.)] {
        let size = Size::new(width, 520.);
        settle(&mut app, &mut renderer, &mut cache, size, Some(location)).await;
        let mut ui = UserInterface::build(
            app.center(),
            size,
            std::mem::take(&mut cache),
            &mut renderer,
        );
        let mut labels = UiBounds::default();
        let mut viewport = Viewport::default();
        ui.operate(&renderer, &mut labels);
        ui.operate(&renderer, &mut viewport);
        let mounted = labels
            .labels
            .iter()
            .filter(|(s, _)| s.starts_with("Item "))
            .count();
        assert!(mounted < count / 2, "mounted {mounted} of {count} items");
        let visible: Vec<_> = labels
            .labels
            .iter()
            .filter_map(|(label, b)| {
                let point = iced::Point::new(b.x + 0.2, b.center().y - viewport.dy);
                viewport
                    .bounds
                    .contains(point)
                    .then_some((label.as_str(), point))
            })
            .collect();
        if location == 0. || location == 1. {
            let label = if location == 0. {
                "First"
            } else {
                "Tail marker"
            };
            let (_, point) = visible
                .iter()
                .find(|(s, _)| *s == label)
                .unwrap_or_else(|| panic!("{label} not visible: {visible:?}"));
            click_at(&mut ui, &mut renderer, *point);
            let at = app.chat_selection.borrow().anchor.expect("text hit");
            assert_eq!(at.byte, 0);
            if location == 0. {
                top = Some(at);
            } else {
                let mut selection = app.chat_selection.borrow_mut();
                selection.anchor = top;
                selection.focus = Some(at);
            }
        } else {
            assert!(
                visible.iter().any(|(s, _)| s.starts_with("Item ")),
                "blank middle"
            );
        }
        cache = ui.into_cache();
    }
    assert_eq!(
        copied_text(app.update_inner(Message::CopySelection)).await,
        expected + "\n\n"
    );
}

#[tokio::test]
async fn returning_to_measured_reply_preserves_visible_text_and_scroll_anchor() {
    let source: String = (0..160)
        .map(|i| {
            format!(
                "Paragraph {i}: {}\n\n",
                "Unicode λ and wrapping text. ".repeat(1 + i % 24)
            )
        })
        .collect();
    let mut app = fixture(&"Earlier line.  \n".repeat(24));
    let session = Arc::make_mut(&mut app.current_session.as_mut().unwrap().session);
    let reply = Entry::new(EntryKind::Reply { final_at: None }, source);
    session.entries.push(reply);
    for i in 0..90 {
        session.entries.push(Entry::new(
            EntryKind::Reply { final_at: None },
            format!("Following {i}"),
        ));
    }
    let session_id = session.id.clone();
    let h = app.harness.as_ref().unwrap().clone();
    h.store.save_session(session).unwrap();
    h.insert(session.clone());
    app.rebuild_transcript();
    app.prepare_visible();
    let mut renderer = header_renderer();
    let size = Size::new(525., 540.);
    let mut cache = Cache::new();
    for offset in [0., 950., 2400., 4100.] {
        move_to(&app, &mut renderer, &mut cache, size, offset);
        settle(&mut app, &mut renderer, &mut cache, size, None).await;
    }
    let (offset, (label, y)) = visible_text(&app, &mut renderer, &mut cache, size);
    settle(&mut app, &mut renderer, &mut cache, size, Some(1.)).await;
    move_to(&app, &mut renderer, &mut cache, size, offset);
    settle(&mut app, &mut renderer, &mut cache, size, None).await;
    let (_, (restored, restored_y)) = visible_text(&app, &mut renderer, &mut cache, size);
    assert_eq!(restored, label);
    assert!(
        (restored_y - y).abs() < 10.,
        "same text moved from {y} to {restored_y}"
    );

    let other = Session::new(app.smoke_dir.clone().unwrap(), &app.catalog.settings);
    let other_id = other.id.clone();
    h.store.save_session(&other).unwrap();
    for id in [other_id, session_id] {
        drive_messages(
            &mut app,
            &mut renderer,
            &mut cache,
            size,
            vec![Message::Select(id)],
        )
        .await;
        settle(&mut app, &mut renderer, &mut cache, size, None).await;
    }
    assert!(!app.auto_scroll);
    let (_, (restored, restored_y)) = visible_text(&app, &mut renderer, &mut cache, size);
    assert_eq!(restored, label);
    assert!((restored_y - y).abs() < 10.);
}

async fn drive_messages(
    app: &mut App,
    renderer: &mut iced::Renderer,
    cache: &mut Cache,
    size: Size,
    messages: Vec<Message>,
) {
    drive_ui_messages(App::center, app, renderer, cache, size, messages).await;
}

fn move_to(app: &App, renderer: &mut iced::Renderer, cache: &mut Cache, size: Size, y: f32) {
    let mut ui = UserInterface::build(app.center(), size, std::mem::take(cache), renderer);
    ui.operate(
        renderer,
        &mut iced::advanced::widget::operation::scrollable::scroll_to::<()>(
            "chat".into(),
            scrollable::AbsoluteOffset {
                x: None,
                y: Some(y),
            },
        ),
    );
    *cache = ui.into_cache();
}
fn visible_text(
    app: &App,
    renderer: &mut iced::Renderer,
    cache: &mut Cache,
    size: Size,
) -> (f32, (String, f32)) {
    let mut ui = UserInterface::build(app.center(), size, std::mem::take(cache), renderer);
    let mut viewport = Viewport::default();
    let mut labels = UiBounds::default();
    ui.operate(renderer, &mut labels);
    ui.operate(renderer, &mut viewport);
    let first = labels
        .labels
        .into_iter()
        .find_map(|(label, b)| {
            let y = b.y - viewport.dy;
            (label.starts_with("Paragraph ")
                && y < viewport.bounds.y + viewport.bounds.height
                && y + b.height > viewport.bounds.y)
                .then_some((label, y))
        })
        .unwrap();
    *cache = ui.into_cache();
    (viewport.dy, first)
}

fn streaming_fixture(source: &str) -> App {
    let mut app = fixture(source);
    let session = Arc::unwrap_or_clone(app.current_session.take().unwrap().session);
    app.harness.as_ref().unwrap().insert(session);
    app.refresh();
    app
}

async fn append_text(
    app: &mut App,
    renderer: &mut iced::Renderer,
    cache: &mut Cache,
    size: Size,
    text: &str,
) {
    app.harness
        .as_ref()
        .unwrap()
        .edit(app.selected.as_ref().unwrap(), |s| {
            s.entries[0].text.push_str(text)
        })
        .unwrap();
    drive_messages(app, renderer, cache, size, vec![Message::Changed]).await;
    settle(app, renderer, cache, size, None).await;
}

#[tokio::test]
async fn image_paste_preserves_tail_following_and_scrolled_up_position() {
    let source: String = (0..60).map(|i| format!("Paragraph {i}\n\n")).collect();
    let mut app = streaming_fixture(&source);
    let image = radar_core::media::MediaStore::new(app.smoke_dir.as_ref().unwrap().join("images"))
        .image(include_bytes!("../../fixtures/media.png"))
        .unwrap();
    let size = Size::new(620., 520.);
    let mut renderer = header_renderer();
    let mut cache = Cache::new();
    settle(&mut app, &mut renderer, &mut cache, size, Some(1.)).await;
    let (end, _) = visible_text(&app, &mut renderer, &mut cache, size);
    let full_height = app.transcript.viewport;

    for (offset, following) in [(end, true), (end / 2., false)] {
        move_to(&app, &mut renderer, &mut cache, size, offset);
        settle(&mut app, &mut renderer, &mut cache, size, None).await;
        assert_eq!(app.auto_scroll, following);
        let (_, (before_label, _)) = visible_text(&app, &mut renderer, &mut cache, size);

        paste_image(&mut app, &image).await;
        settle(&mut app, &mut renderer, &mut cache, size, None).await;
        assert!(
            app.transcript.viewport >= full_height,
            "a floating attachment must not shorten the transcript viewport"
        );
        assert_eq!(app.auto_scroll, following);
        if following {
            let mut ui = UserInterface::build(
                app.center(),
                size,
                std::mem::take(&mut cache),
                &mut renderer,
            );
            let mut labels = UiBounds::default();
            let mut viewport = Viewport::default();
            ui.operate(&renderer, &mut labels);
            ui.operate(&renderer, &mut viewport);
            let tail = labels.label("Paragraph 59") - iced::Vector::new(0., viewport.dy);
            assert!(
                tail.y >= viewport.bounds.y
                    && tail.y + tail.height
                        <= viewport.bounds.y + viewport.bounds.height
                            - crate::image_view::ATTACHMENT_SIDE
                            - ATTACHMENT_GAP,
                "tail paragraph must stay visible above the attachment when following"
            );
            cache = ui.into_cache();
        } else {
            let (_, (after_label, _)) = visible_text(&app, &mut renderer, &mut cache, size);
            assert_eq!(after_label, before_label);
        }

        {
            let msg = Message::RemoveAttachment(0, app.attachment_epoch);
            dispatch(&mut app, msg).await
        };
        settle(&mut app, &mut renderer, &mut cache, size, None).await;
    }
}

#[tokio::test]
async fn streaming_pauses_on_scroll_and_resumes_on_jump() {
    let source: String = (0..12)
        .map(|i| {
            format!(
                "Paragraph {i}: {}\n\n",
                "Long wrapped lines λ. ".repeat(240)
            )
        })
        .collect();
    let mut app = streaming_fixture(&source);
    let mut cache = Cache::new();
    let mut renderer = header_renderer();
    let size = Size::new(525., 540.);
    settle(&mut app, &mut renderer, &mut cache, size, Some(1.)).await;
    let (bottom, _) = visible_text(&app, &mut renderer, &mut cache, size);
    move_to(&app, &mut renderer, &mut cache, size, bottom / 2.);
    settle(&mut app, &mut renderer, &mut cache, size, None).await;
    let (_, (label, y)) = visible_text(&app, &mut renderer, &mut cache, size);
    append_text(
        &mut app,
        &mut renderer,
        &mut cache,
        size,
        &"Next block.\n\n".repeat(160),
    )
    .await;
    let (_, (now, screen_y)) = visible_text(&app, &mut renderer, &mut cache, size);
    assert_eq!(label, now);
    assert!((screen_y - y).abs() < 10.);
    assert!(
        !app.auto_scroll,
        "layout changes must not resume following the tail"
    );

    drive_messages(
        &mut app,
        &mut renderer,
        &mut cache,
        size,
        vec![Message::JumpToLatest],
    )
    .await;
    settle(&mut app, &mut renderer, &mut cache, size, None).await;
    assert!(app.auto_scroll);

    append_text(
        &mut app,
        &mut renderer,
        &mut cache,
        size,
        &format!("{}Stream tail.", "New tokens.\n\n".repeat(80)),
    )
    .await;
    let mut ui = UserInterface::build(app.center(), size, cache, &mut renderer);
    let mut bounds = UiBounds::default();
    let mut viewport = Viewport::default();
    ui.operate(&renderer, &mut bounds);
    ui.operate(&renderer, &mut viewport);
    let tail = bounds.label("Stream tail.").center() - iced::Vector::new(0., viewport.dy);
    assert!(
        viewport.bounds.contains(tail),
        "newly streamed text must be visible"
    );
}

#[tokio::test]
async fn find_refresh_keeps_the_selection_without_scrolling_back() {
    let mut app = streaming_fixture(&format!(
        "Older match.\n\n{}",
        "Conversation.\n\n".repeat(150)
    ));
    let size = Size::new(620., 470.);
    let mut renderer = header_renderer();
    let mut cache = Cache::new();
    settle(&mut app, &mut renderer, &mut cache, size, Some(1.)).await;
    dispatch(&mut app, Message::Find(find::Action::Open)).await;
    assert!(
        app.auto_scroll,
        "opening Find should not detach from the stream"
    );
    dispatch(&mut app, Message::Find(find::Action::Query("match".into()))).await;
    settle(&mut app, &mut renderer, &mut cache, size, None).await;
    assert!(
        !app.auto_scroll,
        "revealing the older match should pause following"
    );
    let active = |app: &App| {
        app.find
            .as_ref()
            .unwrap()
            .paint(0, &app.current().unwrap().entries[0])
            .active
            .unwrap()
    };
    let original = active(&app);
    assert_eq!((original.block, original.start, original.end), (0, 6, 11));

    settle(&mut app, &mut renderer, &mut cache, size, Some(1.)).await;
    append_text(
        &mut app,
        &mut renderer,
        &mut cache,
        size,
        &format!("{}New match.", "New tokens.\n\n".repeat(80)),
    )
    .await;
    let mut ui = UserInterface::build(app.center(), size, cache, &mut renderer);
    let mut bounds = UiBounds::default();
    let mut viewport = Viewport::default();
    ui.operate(&renderer, &mut bounds);
    ui.operate(&renderer, &mut viewport);
    assert_eq!(active(&app), original);
    let tail = bounds.label("New match.").center() - iced::Vector::new(0., viewport.dy);
    assert!(
        viewport.bounds.contains(tail),
        "updating matches must not pull the reader back"
    );
    drop(ui);
    dispatch(&mut app, Message::Find(find::Action::Step(false))).await;
    let next = active(&app);
    assert!(next.block > original.block);
    assert_eq!((next.start, next.end), (4, 9));
    dispatch(&mut app, Message::Find(find::Action::Step(false))).await;
    assert_eq!(active(&app), original);
}

#[tokio::test]
async fn find_reveals_offscreen_occurrence_inside_a_virtual_reply_and_wide_code() {
    let filler = "ordinary paragraph with **formatting**.\n\n".repeat(300);
    let wide = format!("{}second NEEDLE", "abcdef".repeat(80));
    let code = "ordinary code line\n".repeat(450);
    let source = format!("first **needle**\n\n{filler}```txt\n{code}{wide}\n{code}```\n\n{filler}");
    let mut app = fixture("a different message");
    let session = Arc::make_mut(&mut app.current_session.as_mut().unwrap().session);
    for i in 0..250 {
        session.entries.push(Entry::new(
            EntryKind::Reply { final_at: None },
            format!("unrelated {i}"),
        ));
    }
    session
        .entries
        .push(Entry::new(EntryKind::Reply { final_at: None }, source));
    app.rebuild_transcript();
    app.prepare_visible();
    let size = Size::new(680., 460.);
    let mut renderer = header_renderer();
    let mut cache = Cache::new();
    async fn key(
        app: &mut App,
        renderer: &mut iced::Renderer,
        cache: &mut Cache,
        size: Size,
        key: keyboard::Key,
        modifiers: keyboard::Modifiers,
    ) {
        let event = iced::Event::Keyboard(keyboard::Event::KeyPressed {
            modified_key: key.clone(),
            key,
            modifiers,
            physical_key: keyboard::key::Physical::Unidentified(
                keyboard::key::NativeCode::Unidentified,
            ),
            location: keyboard::Location::Standard,
            text: None,
            repeat: false,
        });
        let mut ui = UserInterface::build(app.center(), size, std::mem::take(cache), renderer);
        let mut messages = vec![];
        ui.update(
            std::slice::from_ref(&event),
            mouse::Cursor::Unavailable,
            renderer,
            &mut clipboard::Null,
            &mut messages,
        );
        *cache = ui.into_cache();
        messages.push(Message::Event(event));
        drive_messages(app, renderer, cache, size, messages).await;
    }

    let first_unrelated = |app: &App, renderer: &mut iced::Renderer, cache: &mut Cache| {
        let mut ui = UserInterface::build(app.center(), size, std::mem::take(cache), renderer);
        let mut labels = UiBounds::default();
        let mut viewport = Viewport::default();
        ui.operate(renderer, &mut labels);
        ui.operate(renderer, &mut viewport);
        let visible = labels
            .labels
            .into_iter()
            .find_map(|(text, b)| {
                let y = b.center_y() - viewport.dy;
                (text.starts_with("unrelated ")
                    && (viewport.bounds.y..viewport.bounds.y + viewport.bounds.height).contains(&y))
                .then_some(text)
            })
            .expect("visible unrelated entry");
        *cache = ui.into_cache();
        visible
    };

    move_to(&app, &mut renderer, &mut cache, size, 1200.);
    settle(&mut app, &mut renderer, &mut cache, size, None).await;
    let before_open = first_unrelated(&app, &mut renderer, &mut cache);
    key(
        &mut app,
        &mut renderer,
        &mut cache,
        size,
        keyboard::Key::Character("f".into()),
        keyboard::Modifiers::CTRL,
    )
    .await;
    settle(&mut app, &mut renderer, &mut cache, size, None).await;
    assert_eq!(
        first_unrelated(&app, &mut renderer, &mut cache),
        before_open,
        "opening Find must preserve the scrolled transcript"
    );

    dispatch(
        &mut app,
        Message::Find(find::Action::Query("needle".into())),
    )
    .await;
    for (step, label) in [
        (None, "first needle"),
        (Some(false), wide.as_str()),
        (Some(false), "first needle"),
        (Some(true), wide.as_str()),
    ] {
        if let Some(back) = step {
            key(
                &mut app,
                &mut renderer,
                &mut cache,
                size,
                keyboard::Key::Named(keyboard::key::Named::Enter),
                if back {
                    keyboard::Modifiers::SHIFT
                } else {
                    keyboard::Modifiers::NONE
                },
            )
            .await;
        }
        settle(&mut app, &mut renderer, &mut cache, size, None).await;
        let mut ui = UserInterface::build(
            app.center(),
            size,
            std::mem::take(&mut cache),
            &mut renderer,
        );
        let mut labels = UiBounds::default();
        let mut viewport = Viewport::default();
        ui.operate(&renderer, &mut labels);
        ui.operate(&renderer, &mut viewport);
        let target = labels.label(label);
        assert!(
            (viewport.bounds.y..viewport.bounds.y + viewport.bounds.height)
                .contains(&(target.center_y() - viewport.dy)),
            "target {label} outside chat: {target:?}, offset {}",
            viewport.dy
        );
        if label == wide {
            let mut horizontal = Horizontal::default();
            ui.operate(&renderer, &mut horizontal);
            assert!(
                horizontal.ranges.iter().any(|(b, dx)| *dx > 0.
                    && (b.x..=b.x + b.width).contains(&(target.x + target.width - dx))),
                "end of code line not visible"
            );
        }
        cache = ui.into_cache();
    }

    dispatch(&mut app, Message::Find(find::Action::Close)).await;
    settle(&mut app, &mut renderer, &mut cache, size, None).await;
    let mut ui = UserInterface::build(app.center(), size, cache, &mut renderer);
    let mut labels = UiBounds::default();
    let mut viewport = Viewport::default();
    ui.operate(&renderer, &mut labels);
    ui.operate(&renderer, &mut viewport);
    let target = labels.label(&wide);
    assert!(
        (viewport.bounds.y..viewport.bounds.y + viewport.bounds.height)
            .contains(&(target.center_y() - viewport.dy)),
        "closing Find must preserve the revealed position"
    );
}

#[tokio::test]
async fn prompt_rail_browses_independently_and_jumps_across_virtualized_history() {
    use iced::advanced::{layout, widget::Tree};
    let mut app = app();
    let mut session = Session::new("/chat".into(), &app.catalog.settings);
    for i in 0..200 {
        session.accept(format!("Question {i}").into());
        session
            .entries
            .push(Entry::new(EntryKind::Reply { final_at: None }, "Answer"));
    }
    app.selected = Some(session.id.clone());
    app.current_session = Some(snapshot(session));
    app.rebuild_transcript();
    app.prepare_visible();
    let mut renderer = header_renderer();
    let size = Size::new(
        app.catalog.settings.sidebar_width + app.catalog.settings.chat_width + 200.,
        700.,
    );
    app.window_width = size.width;
    app.window_height = size.height;

    let mut ui = UserInterface::build(app.view(), size, Cache::new(), &mut renderer);
    let mut before = Viewport::default();
    ui.operate(&renderer, &mut before);

    let rail_bounds = {
        let mut rail = prompt_rail::rail(
            app.current().unwrap(),
            &app.activity.prompts,
            app.catalog.settings.chat_width,
            0.,
        );
        let mut tree = Tree::new(rail.as_widget());
        rail.as_widget_mut()
            .layout(
                &mut tree,
                &renderer,
                &layout::Limits::new(Size::ZERO, Size::new(before.bounds.width, size.height)),
            )
            .bounds()
    };
    let point = iced::Point::new(
        before.bounds.x + rail_bounds.center_x(),
        rail_bounds.center_y(),
    );
    let click = |ui: &mut UserInterface<'_, Message, Theme, iced::Renderer>,
                 renderer: &mut iced::Renderer| {
        click_at(ui, renderer, point)
            .into_iter()
            .find_map(|m| match m {
                Message::JumpToPrompt(id) => Some(id),
                _ => None,
            })
    };
    let hit = click(&mut ui, &mut renderer).expect("prompt rail target");
    let mut messages = vec![];
    ui.update(
        &[iced::Event::Mouse(mouse::Event::WheelScrolled {
            delta: mouse::ScrollDelta::Lines { x: 0., y: -40. },
        })],
        mouse::Cursor::Available(point),
        &mut renderer,
        &mut clipboard::Null,
        &mut messages,
    );
    assert!(messages.is_empty(), "wheel input stays local to the rail");
    let mut after = Viewport::default();
    ui.operate(&renderer, &mut after);
    assert_eq!(before.dy, after.dy);
    let target = click(&mut ui, &mut renderer).expect("scrolled rail target");
    assert_ne!(hit, target);
    drop(ui);

    let s = app.current().unwrap();
    let i = s.entries.index_of(&target).unwrap();
    let label = s.entries[i].text.clone();
    assert!(matches!(s.entries[i].kind, EntryKind::User { .. }));
    assert!(!app.transcript.order[app.chat_range()].contains(&ActivityRole::Entry.at(i)));
    let size = Size::new(app.center_dimensions().1, 700.);
    let mut cache = Cache::new();
    drive_messages(
        &mut app,
        &mut renderer,
        &mut cache,
        size,
        vec![Message::JumpToPrompt(target)],
    )
    .await;
    settle(&mut app, &mut renderer, &mut cache, size, None).await;
    let mut ui = UserInterface::build(app.center(), size, cache, &mut renderer);
    let mut viewport = Viewport::default();
    ui.operate(&renderer, &mut viewport);
    let mut bounds = UiBounds::default();
    ui.operate(&renderer, &mut bounds);
    let prompt = bounds.label(&label) - iced::Vector::new(0., viewport.dy);
    assert!(
        viewport.bounds.contains(prompt.center()),
        "jump reveals the clicked prompt: {prompt:?}, view={:?}, dy={}, indexed y={}",
        viewport.bounds,
        viewport.dy,
        app.transcript.offset
    );
    assert!(!app.auto_scroll);
}

#[tokio::test]
async fn last_prompt_jump_keeps_the_whole_bottom_viewport_rendered() {
    let mut app = app();
    let mut session = Session::new("/chat".into(), &app.catalog.settings);
    for i in 0..30 {
        session.accept(format!("Question {i}").into());
    }
    let last = session.entries[29].id.clone();
    session.entries.push(Entry::new(
        EntryKind::Reply { final_at: None },
        "Short final reply.",
    ));
    app.selected = Some(session.id.clone());
    app.current_session = Some(snapshot(session));
    app.rebuild_transcript();
    app.prepare_visible();
    let size = Size::new(app.catalog.settings.chat_width + 200., 1000.);
    let mut renderer = header_renderer();
    let mut cache = Cache::new();
    settle(&mut app, &mut renderer, &mut cache, size, Some(1.)).await;

    let visible = |app: &App, renderer: &mut iced::Renderer, cache: &mut Cache| {
        let mut ui = UserInterface::build(app.center(), size, std::mem::take(cache), renderer);
        let mut viewport = Viewport::default();
        let mut labels = UiBounds::default();
        ui.operate(renderer, &mut viewport);
        ui.operate(renderer, &mut labels);
        *cache = ui.into_cache();
        assert!(viewport.dy > 0., "the transcript overflows");
        labels
            .labels
            .into_iter()
            .filter_map(|(label, bounds)| {
                (label.starts_with("Question ")
                    && viewport
                        .bounds
                        .contains(bounds.center() - iced::Vector::new(0., viewport.dy)))
                .then_some(label)
            })
            .collect::<Vec<_>>()
    };
    let before = visible(&app, &mut renderer, &mut cache);
    assert!(before.len() > 3 && before.last().unwrap() == "Question 29");
    drive_messages(
        &mut app,
        &mut renderer,
        &mut cache,
        size,
        vec![Message::JumpToPrompt(last)],
    )
    .await;
    settle(&mut app, &mut renderer, &mut cache, size, None).await;
    assert_eq!(
        visible(&app, &mut renderer, &mut cache),
        before,
        "the clamped jump does not scroll, so earlier visible prompts must not become blank space"
    );
}
