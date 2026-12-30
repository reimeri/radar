use super::*;

fn start_reply(app: &mut App, now: Instant) -> ConversationSnapshot {
    let mut source = snapshot(Session::new("/chat".into(), &app.catalog.settings));
    app.refresh_snapshot(source.clone(), now);
    let text = "Overview λ 東京 — ".repeat(30) + "résumé";
    let reply = Entry::new(EntryKind::Reply { final_at: None }, text);
    source.revision += 1;
    source.status = ConversationStatus::Writing(reply.id.clone());
    source.activity = Activity::Running;
    Arc::make_mut(&mut source.session).entries.push(reply);
    app.refresh_snapshot(source.clone(), now);
    source
}

#[tokio::test(start_paused = true)]
async fn reply_burst_drains_through_normal_updates_without_another_provider_change() {
    use iced::futures::StreamExt;

    let mut app = app();
    let mut changes = updates(&(
        Updates(app.harness.clone().unwrap()),
        app.playback_wake.clone(),
    ));
    changes.next().await.unwrap();
    let mut now = Instant::now();
    let mut source = start_reply(&mut app, now);
    let first = &app.current().unwrap().entries[0].text;
    assert!(!first.is_empty() && source.entries[0].text.starts_with(first));
    assert!(first.len() < source.entries[0].text.len());
    let mut visible = first.len();
    assert!(matches!(changes.next().await, Some(Message::Changed)));
    now += streaming::INTERVAL;
    app.refresh_snapshot(source.clone(), now);
    assert!(app.current().unwrap().entries[0].text.len() > visible);
    visible = app.current().unwrap().entries[0].text.len();
    assert!(visible < source.entries[0].text.len());
    let text = source.entries[0].text.clone() + " 🦀";
    source.revision += 1;
    source.activity = Activity::Idle;
    source.status = ConversationStatus::Completed;
    let finished = &mut Arc::make_mut(&mut source.session).entries[0];
    finished.text.push_str(" 🦀");
    finished.kind = EntryKind::Reply { final_at: Some(1) };
    let completed_at = now + streaming::INTERVAL;
    while visible < text.len() {
        assert!(now < completed_at + streaming::DRAIN);
        assert!(matches!(changes.next().await, Some(Message::Changed)));
        now += streaming::INTERVAL;
        app.refresh_snapshot(source.clone(), now);
        let entry = &app.current().unwrap().entries[0];
        assert!(entry.text.len() > visible && text.starts_with(&entry.text));
        visible = entry.text.len();
        assert_eq!(
            matches!(entry.kind, EntryKind::Reply { final_at: Some(_) }),
            visible == text.len()
        );
    }
    assert!(now > completed_at);
    assert!(!app.refresh_snapshot(source, now));
}

#[tokio::test]
async fn stopping_or_reopening_a_stream_shows_the_full_received_reply() {
    let mut app = app();
    let now = Instant::now();
    let source = start_reply(&mut app, now);
    let text = &source.entries[0].text;
    assert!(app.current().unwrap().entries[0].text.len() < text.len());
    let mut stopping = source.clone();
    stopping.revision += 1;
    stopping.status = ConversationStatus::Stopping;
    app.refresh_snapshot(stopping, now);
    assert_eq!(&app.current().unwrap().entries[0].text, text);
    app.refresh_snapshot(
        snapshot(Session::new("/elsewhere".into(), &app.catalog.settings)),
        now,
    );
    app.refresh_snapshot(source.clone(), now);
    assert_eq!(&app.current().unwrap().entries[0].text, text);
}

#[tokio::test]
async fn selection_survives_streaming_until_markdown_changes_the_selected_text() {
    let mut app = app();
    let mut source = snapshot(Session::new("/chat".into(), &app.catalog.settings));
    let reply = Entry::new(EntryKind::Reply { final_at: None }, "Run [tests][cmd] now");
    source.status = ConversationStatus::Writing(reply.id.clone());
    source.activity = Activity::Running;
    Arc::make_mut(&mut source.session).entries.push(reply);
    let mut now = Instant::now();
    app.refresh_snapshot(source.clone(), now);
    let selected = "Run [tests]";
    select_chat_range(&app, 0, (0, 0, selected.len()));
    for suffix in [
        " please.",
        "\n\nThen check the result.",
        "\n\n[cmd]: https://example.com",
    ] {
        assert_eq!(app.chat_text().as_deref(), Some(selected));
        source.revision += 1;
        Arc::make_mut(&mut source.session).entries[0]
            .text
            .push_str(suffix);
        now += Duration::from_secs(1);
        while app.current().unwrap().entries[0].text != source.entries[0].text {
            assert!(app.refresh_snapshot(source.clone(), now));
            now += Duration::from_secs(1);
        }
    }
    assert!(app.chat_text().is_none());
}

#[tokio::test]
async fn streaming_reparse_invalidates_even_a_zero_length_selection_anchor() {
    let mut app = app();
    let path = app.smoke_dir.clone().unwrap();
    stored_session(&mut app, path).await;
    let h = app.harness.as_ref().unwrap().clone();
    let id = app.selected.clone().unwrap();
    h.edit(&id, |s| {
        s.entries
            .push(Entry::new(EntryKind::Reply { final_at: None }, "*é"))
    })
    .unwrap();
    dispatch(&mut app, Message::Changed).await;
    let at = Position {
        entry: 0,
        block: 0,
        byte: 1,
    };
    {
        let mut selection = app.chat_selection.borrow_mut();
        selection.anchor = Some(at);
        selection.focus = Some(at);
        selection.dragging = true;
    }
    h.edit(&id, |s| {
        s.entries.push(Entry::new(
            EntryKind::Reasoning,
            "**Unrelated later activity**",
        ));
        s.entries.push(Entry::new(
            EntryKind::Reply { final_at: None },
            "Later response",
        ));
    })
    .unwrap();
    dispatch(&mut app, Message::Changed).await;
    assert_eq!(app.chat_selection.borrow().anchor, Some(at));
    assert!(
        app.chat_selection.borrow().dragging,
        "appends must not interrupt selection of unchanged earlier content"
    );
    h.edit(&id, |s| s.entries[0].text.push('*')).unwrap();
    dispatch(&mut app, Message::Changed).await;
    assert!(app.chat_selection.borrow().anchor.is_none());
    assert!(!app.chat_selection.borrow().dragging);
}
#[tokio::test]
async fn transcript_shows_current_rows_across_scroll_resize_and_identity_changes() {
    use iced_runtime::{UserInterface, user_interface::Cache};
    const TOTAL_ENTRIES: usize = 64;
    let mut app = app();
    let h = app.harness.clone().unwrap();
    let make_session = |tag: &str| {
        let mut session = Session::new(h.store.root().into(), &Settings::default());
        for i in 0..TOTAL_ENTRIES {
            session.entries.push(Entry::new(
                EntryKind::Reply { final_at: None },
                format!(
                    "Message {i:03} in {tag}: {}",
                    "asymmetric café text. ".repeat(6).trim_end()
                ),
            ));
        }
        h.store.save_session(&session).unwrap();
        h.insert(session).id.clone()
    };
    let first = make_session("first");
    dispatch(&mut app, Message::Select(first.clone())).await;
    app.auto_scroll = false;
    app.transcript.viewport = 600.;
    app.transcript.offset = 1200.;
    app.prepare_visible();
    let mut renderer = crate::test_renderer::new(16.);
    let mut build = |app: &App, cache, width| {
        let mut ui = UserInterface::build(
            app.center(),
            iced::Size::new(width, 900.),
            cache,
            &mut renderer,
        );
        let mut bounds = UiBounds::default();
        ui.operate(&renderer, &mut bounds);
        let mounted: Vec<_> = bounds
            .labels
            .into_iter()
            .filter(|(text, _)| text.starts_with("Message "))
            .collect();
        assert!(!mounted.is_empty() && mounted.len() < TOTAL_ENTRIES / 2);
        (ui.into_cache(), mounted)
    };
    let (cache, initial) = build(&app, Cache::new(), 960.);
    let visible = app.transcript.visible();
    let row_height = app.transcript.height(visible.start);
    app.transcript.offset += row_height;
    app.prepare_visible();
    let (cache, scrolled) = build(&app, cache, 960.);
    assert_eq!(scrolled[0].0, initial[1].0);
    app.transcript.offset -= row_height;
    app.prepare_visible();
    let (cache, returned) = build(&app, cache, 960.);
    assert!(
        returned
            .iter()
            .map(|r| &r.0)
            .eq(initial.iter().map(|r| &r.0))
    );

    let (cache, narrow) = build(&app, cache, 420.);
    assert_eq!(narrow[0].0, initial[0].0);
    assert!(narrow[0].1.height > initial[0].1.height);
    let index = app.transcript.order[visible.start].source();
    let replacement = "Message with updated café text.";
    h.edit(&first, |session| {
        session.entries[index].text = replacement.into()
    })
    .unwrap();
    dispatch(&mut app, Message::Changed).await;
    let (cache, updated) = build(&app, cache, 420.);
    assert_eq!(updated[0].0, replacement);

    dispatch(&mut app, Message::Select(make_session("second"))).await;
    let (_, switched) = build(&app, cache, 420.);
    assert!(switched.iter().all(|(text, _)| text.contains("in second:")));
}

async fn settle_chat(
    app: &mut App,
    mut cache: iced_runtime::user_interface::Cache,
    renderer: &mut iced::Renderer,
    size: iced::Size,
) -> iced_runtime::user_interface::Cache {
    use iced::futures::StreamExt;
    use iced_runtime::UserInterface;
    let mut operations: Vec<Box<dyn iced::advanced::widget::Operation>> = vec![];
    for _ in 0..32 {
        let mut ui = UserInterface::build(app.center(), size, cache, renderer);
        for mut operation in operations.drain(..) {
            ui.operate(renderer, operation.as_mut());
        }
        let mut messages = vec![];
        ui.update(
            &[iced::Event::Window(window::Event::RedrawRequested(
                iced::time::Instant::now(),
            ))],
            mouse::Cursor::Unavailable,
            renderer,
            &mut iced::advanced::clipboard::Null,
            &mut messages,
        );
        cache = ui.into_cache();
        if messages.is_empty() {
            return cache;
        }
        let mut tasks: std::collections::VecDeque<_> = messages
            .into_iter()
            .map(|message| app.update_inner(message))
            .collect();
        while let Some(task) = tasks.pop_front() {
            if let Some(mut stream) = iced_runtime::task::into_stream(task) {
                while let Some(action) = stream.next().await {
                    match action {
                        iced_runtime::Action::Widget(operation) => operations.push(operation),
                        iced_runtime::Action::Output(message) => {
                            tasks.push_back(app.update_inner(message))
                        }
                        _ => panic!("geometry feedback must not cause external side effects"),
                    }
                }
            }
        }
    }
    panic!("transcript geometry did not settle");
}

#[tokio::test]
async fn fitting_chat_expansions_keep_prose_mounted_with_real_viewport_feedback() {
    use iced_runtime::user_interface::Cache;

    let mut app = app();
    let mut session = Session::new(app.smoke_dir.clone().unwrap(), &app.catalog.settings);
    session.entries.push(user_entry(
        "Please examine these changes.\n\nKeep the first message visible.",
    ));
    session.entries.push(Entry::new(
        EntryKind::Reply { final_at: None },
        "I will inspect the **implementation**.\n\nThen I will verify the behavior.",
    ));
    let mut groups = vec![];
    let mut prose = vec![0, 1];
    for count in [13, 7] {
        let head = session.entries.len();
        for i in 0..count {
            session.entries.push(Entry::new(
                EntryKind::Reasoning,
                format!("**Checking item {i}**"),
            ));
            session.entries.push(Entry::new(
                EntryKind::Tool {
                    name: "exec_command".into(),
                    input: format!(r#"{{"cmd":"check item {i}"}}"#),
                    output: "Checked".into(),
                    complete: true,
                    failed: false,
                    command_status: None,
                    cell_id: None,
                    parent: None,
                    media: vec![],
                    web: None,
                },
                "",
            ));
        }
        groups.push((
            session.entries[head].id.clone(),
            ActivityRole::Entry.at(head + 1),
        ));
        prose.push(session.entries.len());
        session.entries.push(Entry::new(EntryKind::Reply { final_at: None },
            "Checks completed.\n\n- First result\n- Second result\nAll expected content remains visible."));
    }
    app.selected = Some(session.id.clone());
    app.current_session = Some(snapshot(session));
    app.rebuild_transcript();
    app.prepare_visible();
    let mut renderer = crate::test_renderer::new(16.);
    let mut tall = iced::Size::new(930., 1200.);
    let mut cache = settle_chat(&mut app, Cache::new(), &mut renderer, tall).await;
    assert!(app.transcript.viewport > 0. && app.transcript.viewport < tall.height);
    let chrome = tall.height - app.transcript.viewport;
    for ((group, tool), follow) in groups.iter().zip([false, true]) {
        assert!(!app.transcript.order.contains(tool));
        app.auto_scroll = follow;
        let _ = app.update_inner(Message::ToggleGroup(group.clone()));
        cache = settle_chat(&mut app, cache, &mut renderer, tall).await;
        if app.transcript.total() >= app.transcript.viewport {
            tall = iced::Size::new(930., (app.transcript.total() + chrome + 120.).ceil());
            cache = settle_chat(&mut app, cache, &mut renderer, tall).await;
        }
        assert!(
            app.transcript.total() < app.transcript.viewport,
            "total={} viewport={}",
            app.transcript.total(),
            app.transcript.viewport
        );
        assert_eq!(app.transcript.offset, 0.);
        assert_eq!(app.transcript.visible(), 0..app.transcript.order.len());
        assert!(app.transcript.order[app.transcript.visible()].contains(tool));
        for &index in &prose {
            assert!(
                app.transcript.order[app.transcript.visible()]
                    .contains(&ActivityRole::Entry.at(index))
            );
            let rendered = entry_text(&app, index);
            let entry = &app.current().unwrap().entries[index];
            if matches!(entry.kind, EntryKind::User { .. }) {
                assert_eq!(rendered, entry.text);
            } else {
                assert!(rendered.contains("implementation") || rendered.contains("First result"));
                assert!(
                    !rendered.contains("**") && !rendered.contains("- First result"),
                    "prepared prose must render Markdown, not the raw-source fallback"
                );
            }
        }
        let short = iced::Size::new(930., (app.transcript.total() * 0.5 + chrome).ceil());
        cache = settle_chat(&mut app, cache, &mut renderer, short).await;
        assert!(
            app.transcript.total() > app.transcript.viewport,
            "the short pane overflows"
        );
        cache = settle_chat(&mut app, cache, &mut renderer, tall).await;
        assert_eq!(app.transcript.offset, 0.);
        assert_eq!(app.transcript.visible(), 0..app.transcript.order.len());
        let _ = app.update_inner(Message::ToggleGroup(group.clone()));
        cache = settle_chat(&mut app, cache, &mut renderer, tall).await;
    }
    app.transcript = crate::virtual_list::List::with_overscan(CHAT_OVERSCAN);
    app.view_epoch += 1;
    let id = radar_core::store::id();
    Arc::make_mut(&mut app.current_session.as_mut().unwrap().session).id = id.clone();
    app.selected = Some(id);
    app.rebuild_transcript();
    app.prepare_visible();
    let _ = settle_chat(&mut app, cache, &mut renderer, tall).await;
    assert!(app.transcript.viewport > 0. && app.transcript.viewport < tall.height);
    assert_eq!(app.transcript.visible(), 0..app.transcript.order.len());
}

#[tokio::test]
async fn cold_open_at_bottom_does_not_mount_a_long_historical_prompt() {
    let mut app = app();
    let mut session = Session::new(app.smoke_dir.clone().unwrap(), &app.catalog.settings);
    let prompt = format!(
        "Prompt start\n{}Prompt end",
        "Historical review finding and its supporting evidence.\n".repeat(800)
    );
    session.accept(prompt.clone().into());
    let prompt_id = session.entries[0].id.clone();
    session
        .entries
        .push(Entry::new(EntryKind::Reasoning, "Inspecting the project"));
    session.entries.push(Entry::new(
        EntryKind::Reply { final_at: None },
        "A detailed finding with supporting context. ".repeat(300),
    ));
    session.accept("What should I do next?".into());
    session.entries.push(Entry::new(
        EntryKind::Reply { final_at: None },
        "Latest recommendation",
    ));
    app.harness
        .as_ref()
        .unwrap()
        .store
        .save_session(&session)
        .unwrap();
    dispatch(&mut app, Message::Select(session.id)).await;

    let opened = chat_text(&app);
    assert!(opened.contains("Latest recommendation"));
    assert!(
        !opened.contains("Historical review finding"),
        "first layout should skip the old prompt"
    );
    let _ = app.jump_to_prompt(&prompt_id);
    let jumped = chat_text(&app);
    assert!(jumped.contains("Prompt start"));
    assert!(
        !jumped.contains("Prompt end"),
        "jumping should mount only the beginning"
    );
}

#[tokio::test]
async fn opening_child_at_bottom_measures_offscreen_mounted_rows_without_scrolling() {
    use iced_runtime::{UserInterface, user_interface::Cache};
    use radar_core::agent::subagents::{Child, Profile};

    let mut app = app();
    let mut session = Session::new(app.smoke_dir.clone().unwrap(), &app.catalog.settings);
    session.child = Some(Child {
        parent_id: "parent".into(),
        profile: Profile::Review,
    });
    let overscan = 256.;
    let size = iced::Size::new(900., 600.);
    for i in 0..20 {
        session.entries.push(Entry::new(
            EntryKind::Reply { final_at: None },
            format!("Historical finding {i}"),
        ));
    }
    let earlier_entry = session.entries.len();
    session.entries.push(Entry::new(
        EntryKind::Reply { final_at: None },
        "An earlier finding with **details**.\n\n".repeat(12),
    ));
    let final_entry = session.entries.len();
    session.entries.push(Entry::new(
        EntryKind::Reply { final_at: None },
        "Final report with **verified results**.\n\n".repeat(25),
    ));
    app.selected = Some(session.id.clone());
    app.current_session = Some(snapshot(session));
    app.auto_scroll = true;
    app.transcript = crate::virtual_list::List::with_overscan(overscan);
    app.rebuild_transcript();
    let earlier_pos = app
        .transcript
        .position(ActivityRole::Entry.at(earlier_entry))
        .unwrap();
    assert!(
        app.transcript
            .position(ActivityRole::Entry.at(final_entry))
            .is_some()
    );
    app.transcript
        .measure(ActivityRole::Entry.at(final_entry), 1.);
    app.transcript
        .measure(ActivityRole::Entry.at(earlier_entry), 1.);
    app.transcript.end();
    app.prepare_visible();
    assert!(app.transcript.visible().contains(&earlier_pos));
    assert!(
        app.transcript.visible().start > 0,
        "historical entries remain virtualized"
    );

    let estimate = app.transcript.height(earlier_pos);
    let mut renderer = header_renderer();
    let mut ui = UserInterface::build(app.center(), size, Cache::new(), &mut renderer);
    ui.operate(
        &renderer,
        &mut iced::advanced::widget::operation::scrollable::snap_to::<()>(
            widget::Id::new("chat"),
            scrollable::RelativeOffset::END.into(),
        ),
    );
    let cache = ui.into_cache();
    let _ = settle_chat(&mut app, cache, &mut renderer, size).await;
    assert!(app.auto_scroll);
    assert!(
        app.transcript.height(earlier_pos) > estimate,
        "the tall offscreen mounted reply must be measured rather than retain its estimate"
    );
    let visible = app.transcript.visible();
    assert_eq!(visible.end, app.transcript.order.len());
    assert!(visible.start > 0, "measurement must retain virtualization");
    assert!(entry_text(&app, final_entry).contains("Final report with verified results."));
}

#[tokio::test]
async fn chat_measurements_prepare_newly_exposed_rows_without_a_scroll() {
    let mut app = app();
    let mut session = Session::new(app.smoke_dir.clone().unwrap(), &app.catalog.settings);
    for i in 0..30 {
        session.entries.push(Entry::new(
            EntryKind::Reply { final_at: None },
            format!("**Row {i}** with λ"),
        ));
    }
    app.current_session = Some(snapshot(session));
    app.auto_scroll = false;
    app.rebuild_transcript();
    let viewport = 240.;
    app.transcript.viewport = viewport;
    app.prepare_visible();
    let epoch = app.view_epoch;
    let oversized = viewport + CHAT_OVERSCAN + 100.;
    dispatch(
        &mut app,
        Message::RowSize(epoch, ActivityRole::Entry.at(0), oversized),
    )
    .await;
    assert_eq!(app.transcript.visible(), 0..1);
    assert_eq!(entry_text(&app, 0), "Row 0 with λ");
    dispatch(
        &mut app,
        Message::RowSize(epoch, ActivityRole::Entry.at(0), 20.),
    )
    .await;
    assert_eq!(app.transcript.offset, 0.);
    assert!(app.transcript.visible().end > 1);

    for &row in &app.transcript.order[app.transcript.visible()] {
        let i = row.source();
        assert_eq!(entry_text(&app, i), format!("Row {i} with λ"));
    }
    let total = app.transcript.total();
    let jump = (total - viewport).max(0.) * 0.6;
    dispatch(
        &mut app,
        Message::Scroll(
            epoch,
            ChatViewport {
                top: 0.,
                offset: jump,
                height: viewport,
                content_height: total,
            },
        ),
    )
    .await;
    assert!(app.transcript.visible().start > 1);
    for &row in &app.transcript.order[app.transcript.visible()] {
        let i = row.source();
        assert_eq!(entry_text(&app, i), format!("Row {i} with λ"));
    }

    app.transcript.end();
    app.prepare_visible();
    assert_eq!(app.transcript.visible().end, app.transcript.order.len());
    assert_eq!(entry_text(&app, 29), "Row 29 with λ");
}

#[tokio::test]
async fn popup_transitions_preserve_sidebar_and_chat_scroll() {
    use iced_runtime::{UserInterface, user_interface::Cache};
    let mut app = app();
    let mut session = Session::new(app.smoke_dir.clone().unwrap(), &app.catalog.settings);
    for i in 0..64 {
        session.entries.push(Entry::new(
            EntryKind::Reply { final_at: None },
            format!("Message {i}: asymmetric café text."),
        ));
        app.sessions.push(Arc::new(SessionSummary {
            has_async_question: false,
            origin: None,
            child: None,
            id: format!("scroll-session-{i}"),
            title: format!("Session {i}"),
            project: app.smoke_dir.clone().unwrap(),
            updated: 0,
            interrupted: false,
            needs_attention: false,
            unchecked_completion: false,
            filing: None,
        }));
    }
    app.selected = Some(session.id.clone());
    app.current_session = Some(snapshot(session));
    app.rebuild_transcript();
    app.prepare_visible();
    app.prepare_sidebar();
    let mut renderer = header_renderer();
    let size = iced::Size::new(1280., 900.);
    let mut ui = UserInterface::build(app.view(), size, Cache::new(), &mut renderer);
    let positions = [("sessions", 370.), ("chat", 810.)];
    for (name, y) in positions {
        ui.operate(
            &renderer,
            &mut iced::advanced::widget::operation::scrollable::scroll_to::<()>(
                Id::new(name),
                scrollable::AbsoluteOffset {
                    x: None,
                    y: Some(y),
                },
            ),
        );
    }
    let mut before = UiBounds::default();
    ui.operate(&renderer, &mut before);
    for (name, y) in positions {
        assert!((before.scroll_y(name) - y).abs() < 1.);
    }
    let mut cache = ui.into_cache();
    for (message, expected_popups) in [
        (
            Message::SessionMenu("scroll-session-0".into(), iced::Point::new(120., 230.)),
            (true, false, false),
        ),
        (Message::CloseMenu, (false, false, false)),
        (
            Message::SessionMenu("scroll-session-0".into(), iced::Point::new(120., 230.)),
            (true, false, false),
        ),
        (
            Message::Rename("scroll-session-0".into()),
            (false, true, false),
        ),
        (Message::Dismiss, (false, false, false)),
        (
            Message::Delete("scroll-session-0".into()),
            (false, true, false),
        ),
        (Message::Dismiss, (false, false, false)),
        (Message::ToggleFooterMenu, (false, false, true)),
        (Message::CloseFooterMenu, (false, false, false)),
    ] {
        let transition = format!("{message:?}");
        let _ = app.update(message);
        assert_eq!(
            (
                app.context_menu.is_some(),
                app.modal.is_some(),
                app.footer_menu_open
            ),
            expected_popups,
            "{transition}",
        );
        let mut ui = UserInterface::build(app.view(), size, cache, &mut renderer);
        let mut after = UiBounds::default();
        ui.operate(&renderer, &mut after);
        for (name, _) in positions {
            assert!(
                (before.scroll_y(name) - after.scroll_y(name)).abs() < 1.,
                "{name} scroll changed on {transition}"
            );
        }
        cache = ui.into_cache();
    }
}
