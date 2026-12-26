use super::*;

#[tokio::test]
async fn working_line_follows_quiet_turn_gaps_not_streaming_or_real_activity() {
    let mut app = app();
    let path = app.smoke_dir.clone().unwrap();
    stored_session(&mut app, path.clone()).await;
    let id = app.selected.clone().unwrap();
    let h = app.harness.clone().unwrap();
    h.edit(&id, |s| s.accept("Review this change".into()))
        .unwrap();
    app.refresh();

    let has_working_tail = |app: &App| {
        let rows = &app.transcript.order;
        let mut working = rows
            .iter()
            .filter(|row| row.role() == ActivityRole::Working);
        let Some(row) = working.next() else {
            return false;
        };
        assert_eq!(Some(row), rows.last());
        assert_eq!(row.source() + 1, app.current().unwrap().entries.len());
        assert!(working.next().is_none());
        true
    };
    let update = |app: &mut App, status| {
        app.current_session.as_mut().unwrap().status = status;
        app.append_transcript();
        has_working_tail(app)
    };
    assert!(update(&mut app, ConversationStatus::Connecting));
    for status in [
        ConversationStatus::Stopping,
        ConversationStatus::NeedsAttention,
        ConversationStatus::CompactingContext,
        ConversationStatus::Completed,
    ] {
        assert!(!update(&mut app, status));
    }

    let reply = Entry::new(EntryKind::Reply { final_at: None }, "Checking the tests.");
    let writing = ConversationStatus::Writing(reply.id.clone());
    h.edit(&id, |s| s.entries.push(reply)).unwrap();
    app.refresh();
    assert!(!update(&mut app, writing));
    assert!(update(&mut app, ConversationStatus::Thinking));

    h.edit(&id, |s| {
        s.entries
            .push(Entry::new(EntryKind::Reasoning, "Inspecting the fixture"))
    })
    .unwrap();
    app.refresh();
    assert!(!update(&mut app, ConversationStatus::Thinking));
    assert_eq!(
        app.transcript.order.last().unwrap().role(),
        ActivityRole::Activity
    );

    h.edit(&id, |s| {
        s.entries
            .push(Entry::new(EntryKind::Notice, "Retrying the request"))
    })
    .unwrap();
    app.refresh();
    assert!(update(&mut app, ConversationStatus::Connecting));
    stored_session(&mut app, path).await;
    assert!(!has_working_tail(&app));
}

#[tokio::test]
async fn user_messages_render_and_copy_literally_after_newline_and_paste() {
    let mut app = app();
    let root = app.smoke_dir.clone().unwrap();
    stored_session(&mut app, root).await;
    type_message(&mut app, "First line λ").await;
    dispatch(
        &mut app,
        Message::Editor(text_editor::Action::Edit(text_editor::Edit::Enter)),
    )
    .await;
    let _ = app.update(Message::Paste);
    dispatch(
        &mut app,
        Message::AttachmentLoaded(Ok(crate::attachments::Input::Text(
            "**literal**\n\n  indented\n![not an image](missing.png)".into(),
        ))),
    )
    .await;
    let expected = "First line λ\n**literal**\n\n  indented\n![not an image](missing.png)";
    assert_eq!(app.editor.text(), expected);
    send_current(&mut app).await;
    let id = app.selected.clone().unwrap();
    let h = app.harness.as_ref().unwrap().clone();
    h.edit(&id, |s| {
        s.entries.push(Entry::new(
            EntryKind::Reply { final_at: None },
            "**Still Markdown**",
        ));
    })
    .unwrap();
    dispatch(&mut app, Message::Changed).await;
    let saved = h.store.load_session(&id).unwrap();
    assert_eq!(saved.entries[0].text, expected);

    let assistant = saved
        .entries
        .iter()
        .position(|e| matches!(e.kind, EntryKind::Reply { .. }))
        .unwrap();
    for (index, expected_text) in [(0, expected), (assistant, "Still Markdown")] {
        let text = displayed_text(
            app.entry_view(&saved.entries[index], index),
            Size::new(800., 600.),
        );
        assert_eq!(text, expected_text);
    }

    app.transcript.viewport = 1.;
    app.transcript
        .measure(ActivityRole::Entry.at(assistant), 2000.);
    app.transcript.end();
    app.prepare_visible();
    assert!(!app.transcript.order[app.transcript.visible()].contains(&ActivityRole::Entry.at(0)));
    select_chat_range(&app, 0, (0, 0, expected.len()));
    assert_eq!(
        copied_text(app.update_inner(Message::CopySelection)).await,
        expected
    );
}

#[tokio::test]
async fn prompt_preview_counts_wrapped_lines_at_the_current_width() {
    let mut app = app();
    let mut session = Session::new(app.smoke_dir.clone().unwrap(), &app.catalog.settings);
    let source = format!(
        "{}A final line with a little more text and a distinctive ending: café.",
        "line\n".repeat(crate::message_window::PROMPT_PREVIEW_LINES - 1)
    );
    session.accept(source.clone().into());
    let step = "Pan east past the old lookout.";
    session.accept(
        format!(
            "Map\n{}",
            format!("{step}\n").repeat(crate::message_window::PROMPT_PREVIEW_LINES)
        )
        .into(),
    );
    app.current_session = Some(snapshot(session));
    app.rebuild_transcript();
    app.prepare_visible();

    let render = |app: &App, width| {
        let entry = &app.current().unwrap().entries[0];
        displayed_text(app.entry_view(entry, 0), Size::new(width, 800.))
    };
    let other = &app.current().unwrap().entries[1];
    let bounds = ui_bounds(app.entry_view(other, 1), Size::new(360., 800.));
    assert!(bounds.label(step).height < 1.5 * bounds.label("Map").height);
    let narrow = render(&app, 180.);
    assert!(narrow.contains("A final") && !narrow.contains("café."));
    assert_eq!(render(&app, 1200.), source);
    let id = app.current().unwrap().entries[0].id.clone();
    dispatch(&mut app, Message::TogglePrompt(id)).await;
    assert!(render(&app, 180.).contains(&source));
}

#[test]
fn chat_link_destinations_resolve_local_paths_and_restrict_schemes() {
    let project = Path::new("/work/project");
    for (link, expected) in [
        ("docs/report%20λ.pdf", "/work/project/docs/report λ.pdf"),
        ("../shared/readme.md", "/work/shared/readme.md"),
        ("./-report.txt", "/work/project/-report.txt"),
        ("/tmp/report%20one.pdf", "/tmp/report one.pdf"),
        ("file:///tmp/report%20two.pdf", "/tmp/report two.pdf"),
        ("file://localhost/tmp/report.pdf", "/tmp/report.pdf"),
        (
            "https://example.org/docs?q=one#section",
            "https://example.org/docs?q=one#section",
        ),
        ("http://example.org/", "http://example.org/"),
    ] {
        assert_eq!(
            link_destination(link, Some(project)).unwrap(),
            if expected.starts_with("http") {
                LinkDestination::Web(expected.into())
            } else {
                LinkDestination::File(expected.into(), preview::Mode::Rendered)
            },
            "{link}"
        );
    }
    assert_eq!(
        link_destination("/tmp/absolute.txt", None).unwrap(),
        LinkDestination::File("/tmp/absolute.txt".into(), preview::Mode::Rendered)
    );
    assert!(link_destination("relative.txt", None).is_err());
    for link in [
        "",
        "javascript:alert(1)",
        "data:text/plain,hello",
        "mailto:user@example.org",
        "file://remote-host/tmp/report.pdf",
        "//remote-host/tmp/report.pdf",
    ] {
        assert!(link_destination(link, Some(project)).is_err(), "{link}");
    }
}

#[tokio::test]
async fn file_manager_targets_folders_for_mime_and_original_items_for_dbus() {
    let project = tempfile::tempdir().unwrap();
    let folder = project.path().join("my docs");
    std::fs::create_dir(&folder).unwrap();
    let file = folder.join("notes #1.md");
    std::fs::write(&file, "Notes").unwrap();
    let (directory, method, uri) = file_manager_request(&file).await.unwrap();
    assert_eq!(directory, folder);
    assert_eq!(method, "ShowItems");
    assert_eq!(uri.scheme(), "file");
    assert!(uri.as_str().ends_with("/my%20docs/notes%20%231.md"));
    let (directory, method, uri) = file_manager_request(&folder).await.unwrap();
    assert_eq!(directory, folder);
    assert_eq!(method, "ShowFolders");
    assert_eq!(uri.to_file_path().unwrap(), folder);
    assert!(file_manager_request(&folder.join("missing")).await.is_err());
}

fn ctrl_f() -> Message {
    Message::Event(iced::Event::Keyboard(keyboard::Event::KeyPressed {
        key: keyboard::Key::Character("f".into()),
        modified_key: keyboard::Key::Character("f".into()),
        physical_key: keyboard::key::Physical::Code(keyboard::key::Code::KeyF),
        location: keyboard::Location::Standard,
        modifiers: keyboard::Modifiers::CTRL,
        text: None,
        repeat: false,
    }))
}

#[tokio::test]
async fn find_discards_obsolete_queries_and_sessions_without_touching_drafts() {
    let mut app = app();
    let path = app.smoke_dir.clone().unwrap();
    stored_session(&mut app, path.clone()).await;
    let id = app.selected.clone().unwrap();
    let h = app.harness.clone().unwrap();
    h.edit(&id, |s| {
        s.entries.push(Entry::new(
            EntryKind::Reply { final_at: None },
            "old **needle** new",
        ))
    })
    .unwrap();
    dispatch(&mut app, Message::Changed).await;
    type_message(&mut app, "keep this draft").await;
    dispatch(&mut app, ctrl_f()).await;
    let old = app.update(Message::Find(find::Action::Query("old".into())));
    dispatch(
        &mut app,
        Message::Find(find::Action::Query("needle".into())),
    )
    .await;
    drain(&mut app, old).await;
    let session = app.current().unwrap();
    let paint = app.find.as_ref().unwrap().paint(0, &session.entries[0]);
    let active = paint.active.unwrap();
    assert_eq!((active.start, active.end), (4, 10));
    h.edit(&id, |s| s.entries[0].text.push_str(" needle"))
        .unwrap();
    dispatch(&mut app, Message::Changed).await;
    dispatch(&mut app, Message::ToggleSettings).await;
    let paint = app
        .find
        .as_ref()
        .unwrap()
        .paint(0, &app.current().unwrap().entries[0]);
    assert_eq!(paint.block(0).len(), 2);
    assert_eq!(paint.active, Some(active));
    dispatch(&mut app, footer_key(keyboard::key::Named::Escape)).await;
    assert!(app.find.is_none() && app.right_panel == Some(RightPanel::Settings));
    assert_eq!(app.editor.text(), "keep this draft");
    dispatch(&mut app, ctrl_f()).await;
    use iced::futures::StreamExt;
    let task = app.update(Message::Find(find::Action::Query("needle".into())));
    let mut actions = iced_runtime::task::into_stream(task).unwrap();
    let (serial, results) = loop {
        if let iced_runtime::Action::Output(Message::Find(find::Action::Finished(serial, result))) =
            actions.next().await.unwrap()
        {
            break (serial, result.unwrap().unwrap());
        }
    };
    let source = results.source.clone();
    assert!(results.hits(0, &source[0]).is_some());
    stored_session(&mut app, path).await;
    dispatch(&mut app, ctrl_f()).await;
    dispatch(
        &mut app,
        Message::Find(find::Action::Finished(serial, Ok(Some(results)))),
    )
    .await;
    let find = app.find.as_ref().unwrap();
    assert!(find.query.is_empty());
    assert!(find.reveal.is_none());
    let paint = find.paint(0, &source[0]);
    assert!(paint.block(0).is_empty());
    assert!(paint.active.is_none());
}

#[tokio::test]
async fn message_footers_copy_source_and_only_date_recorded_replies() {
    let mut app = app();
    let mut session = Session::new("/chat".into(), &app.catalog.settings);
    session.accept("First prompt".into());
    session
        .entries
        .push(Entry::new(EntryKind::Reply { final_at: None }, "An update"));
    let image = radar_core::media::MediaStore::new(app.smoke_dir.as_ref().unwrap().join("images"))
        .image(include_bytes!("../../fixtures/media.png"))
        .unwrap();
    session.accept(radar_core::store::UserMessage {
        attachments: vec![radar_core::chat_attachment::ChatAttachment::Image(image)],
        ..Default::default()
    });
    session.entries.push(Entry::new(
        EntryKind::Reply {
            final_at: Some(1_757_968_440),
        },
        "A **new reply**",
    ));
    app.current_session = Some(snapshot(session));
    app.rebuild_transcript();
    app.prepare_visible();

    let session = app.current().unwrap();
    let mut renderer = header_renderer();
    for (i, entry) in session.entries.iter().enumerate() {
        let size = Size::new(600., 160.);
        let row = ActivityRole::Entry.at(i);
        let mut ui = iced_runtime::UserInterface::build(
            app.message_row(session, entry, row),
            size,
            iced_runtime::user_interface::Cache::new(),
            &mut renderer,
        );
        let mut bounds = UiBounds::default();
        ui.operate(&renderer, &mut bounds);
        let mut later = entry.clone();
        match &mut later.kind {
            EntryKind::User { sent_at, .. }
            | EntryKind::Reply {
                final_at: Some(sent_at),
            } => {
                *sent_at += 86_400;
                let changed = displayed_text(app.message_row(session, &later, row), size);
                assert_ne!(bounds.text_content(), changed);
            }
            EntryKind::Reply { final_at: None } => {
                assert_eq!(
                    bounds.text_content(),
                    displayed_text(app.activity_row(row), size)
                );
            }
            _ => unreachable!(),
        }
        let copy_messages: Vec<_> = bounds
            .containers
            .iter()
            .flat_map(|r| click_at(&mut ui, &mut renderer, r.center()))
            .filter(|m| matches!(m, Message::CopyTranscript { .. }))
            .collect();
        match i {
            0 => {
                assert!(copy_messages.iter().any(|m| matches!(
                    m,
                    Message::CopyTranscript { entry_id, part: copy::Part::Message, source }
                        if entry_id == &entry.id && source == &entry.text
                )));
            }
            1 => {
                assert!(
                    copy_messages.is_empty(),
                    "progress reply should not have a copy control"
                );
            }
            2 => {
                assert!(
                    copy_messages.is_empty(),
                    "image-only prompt should not have a copy control"
                );
            }
            3 => {
                assert!(copy_messages.iter().any(|m| matches!(
                    m,
                    Message::CopyTranscript { entry_id, part: copy::Part::Message, source }
                        if entry_id == &entry.id && source == "A **new reply**"
                )));
            }
            _ => unreachable!(),
        }
    }
}

#[tokio::test(start_paused = true)]
async fn chat_menu_preserves_selection_and_quotes_as_one_draft_edit() {
    use text_menu::Action;
    let mut app = app();
    let root = app.smoke_dir.clone().unwrap();
    stored_session(&mut app, root).await;
    let id = app.selected.clone().unwrap();
    let source = "Read [this](src/main.rs#L2).\n\n```text\nfirst λ\nsecond\n```";
    app.harness
        .as_ref()
        .unwrap()
        .edit(&id, |s| {
            s.entries
                .push(Entry::new(EntryKind::Reply { final_at: None }, source));
        })
        .unwrap();
    dispatch(&mut app, Message::Changed).await;
    type_message(&mut app, "Draft").await;
    dispatch(&mut app, Message::Editor(text_editor::Action::SelectAll)).await;
    let original = app.editor.cursor();
    let mut renderer = header_renderer();
    let open = {
        let session = app.current().unwrap();
        let body = app.entry_view(&session.entries[0], 0);
        let mut ui = iced_runtime::UserInterface::build(
            pointer_input(body, false, app.chat_selection.clone()),
            Size::new(560., 280.),
            Default::default(),
            &mut renderer,
        );
        let mut bounds = UiBounds::default();
        ui.operate(&renderer, &mut bounds);
        let first = bounds.label("first λ");
        let p = iced::Point::new(first.x + 5., first.center_y());
        let at = |block, byte| Position {
            entry: 0,
            block,
            byte,
        };
        let mut selection = app.chat_selection.borrow_mut();
        selection.anchor = Some(at(1, 0));
        selection.focus = Some(at(2, 3));
        drop(selection);
        right_click(&mut ui, &mut renderer, p)
    };
    dispatch(&mut app, open.clone()).await;
    dispatch(&mut app, footer_key(keyboard::key::Named::Escape)).await;
    let expected = "first λ\nsec";
    assert_eq!(
        copied_text(app.update(Message::CopySelection)).await,
        expected
    );
    for (action, text) in [
        (Action::Copy, expected),
        (Action::CopyPart, "first λ\nsecond\n"),
        (Action::CopyMessage, source),
    ] {
        dispatch(&mut app, open.clone()).await;
        assert_eq!(
            copied_text(app.update(Message::TextAction(action))).await,
            text
        );
        assert!(app.context_menu.is_none());
    }
    dispatch(&mut app, open).await;
    dispatch(&mut app, Message::TextAction(Action::Quote)).await;
    assert_eq!(app.editor.text(), "Draft\n\n> first λ\n> sec\n\n");
    assert_eq!(app.current().unwrap().entries.len(), 1);
    dispatch(&mut app, Message::ComposerHistory(Direction::Undo)).await;
    assert_eq!(app.editor.text(), "Draft");
    assert_eq!(app.editor.cursor(), original);
}
