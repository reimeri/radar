use super::*;

#[tokio::test(start_paused = true)]
async fn background_polling_adjusts_an_existing_wait_without_restarting_it() {
    let mut app = app();
    let focus = app.focus.clone();
    let foreground = Duration::from_secs(3);
    let background = Duration::from_secs(10);
    let set_focus = |app: &mut App, event| {
        let _ = app.update(Message::Event(iced::Event::Window(event)));
    };
    set_focus(&mut app, window::Event::Focused);
    let start = tokio::time::Instant::now();
    let wait = focus.wait(foreground, background);
    tokio::pin!(wait);
    assert!(iced::futures::poll!(&mut wait).is_pending());
    tokio::time::advance(Duration::from_secs(1)).await;
    set_focus(&mut app, window::Event::Unfocused);
    assert!(iced::futures::poll!(&mut wait).is_pending());
    tokio::time::advance(foreground).await;
    assert!(iced::futures::poll!(&mut wait).is_pending());
    wait.await;
    assert_eq!(start.elapsed(), background);

    let start = tokio::time::Instant::now();
    let next = focus.wait(foreground, background);
    tokio::pin!(next);
    assert!(iced::futures::poll!(&mut next).is_pending());
    tokio::time::advance(foreground).await;
    set_focus(&mut app, window::Event::Focused);
    next.await;
    assert_eq!(start.elapsed(), foreground);
}

#[tokio::test]
async fn window_subscription_ignores_motion_and_redraws() {
    use iced::futures::{StreamExt, stream};
    use iced_runtime::futures::subscription;
    let events = [
        iced::Event::Mouse(mouse::Event::CursorMoved {
            position: iced::Point::new(125., 77.),
        }),
        iced::Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)),
        iced::Event::Window(window::Event::RedrawRequested(std::time::Instant::now())),
        iced::Event::Window(window::Event::CloseRequested),
    ];
    let mut messages = Vec::new();
    for recipe in subscription::into_recipes(window_events()) {
        let input = stream::iter(
            events
                .clone()
                .map(|event| subscription::Event::Interaction {
                    window: window::Id::unique(),
                    event,
                    status: iced::event::Status::Ignored,
                }),
        )
        .boxed();
        messages.extend(recipe.stream(input).collect::<Vec<_>>().await);
    }
    assert!(matches!(
        messages.as_slice(),
        [Message::Event(iced::Event::Window(
            window::Event::CloseRequested
        ))]
    ));
}

#[tokio::test]
async fn escape_dismisses_ui_before_stopping_only_the_selected_running_agent() {
    let mut app = app();
    let path = app.smoke_dir.clone().unwrap();
    stored_session(&mut app, path.clone()).await;
    let h = app.harness.clone().unwrap();
    let selected = h.get(app.selected.as_ref().unwrap()).unwrap();
    let other = h.insert(Session::new(path, &app.catalog.settings));
    let escape = escape(false);
    let idle_status = selected.status();
    dispatch(&mut app, escape.clone()).await;
    assert_eq!(selected.status(), idle_status);

    let db = rusqlite::Connection::open(h.store.root().join("sessions.sqlite3")).unwrap();
    db.execute_batch("BEGIN IMMEDIATE").unwrap();
    h.start(&selected.id, Settings::default()).unwrap();
    h.start(&other.id, Settings::default()).unwrap();
    let running = selected.status();
    assert!(selected.is_running() && other.is_running());

    app.context_menu = Some(ContextMenu::At(
        MenuTarget::Session(other.id.clone()),
        iced::Point::ORIGIN,
    ));
    dispatch(&mut app, escape.clone()).await;
    assert!(app.context_menu.is_none());
    assert_eq!(selected.status(), running);

    app.modal = Some(Modal::AddProject);
    dispatch(&mut app, escape.clone()).await;
    assert!(app.modal.is_none());
    assert_eq!(selected.status(), running);

    dispatch(&mut app, Message::ToggleSearch).await;
    dispatch(&mut app, Message::Search("no matches".into())).await;
    dispatch(&mut app, escape.clone()).await;
    assert!(!app.search_active);
    assert!(app.search.is_empty());
    assert_eq!(selected.status(), running);

    for panel in [RightPanel::Settings, RightPanel::Browser] {
        app.right_panel = Some(panel);
        dispatch(&mut app, escape.clone()).await;
        assert!(app.right_panel.is_none());
        assert_eq!(selected.status(), running);
    }

    let other_status = other.status();
    dispatch(&mut app, escape).await;
    assert_eq!(selected.status(), ConversationStatus::Stopping);
    assert_eq!(other.status(), other_status);

    h.stop(&other.id);
    db.execute_batch("ROLLBACK").unwrap();
    settle_turns(&h).await;
}

#[tokio::test]
async fn pending_transitions_block_stale_edits_autosaves_and_measurements() {
    let mut app = app();
    let path = app.smoke_dir.clone().unwrap();
    stored_session(&mut app, path.clone()).await;
    let first = app.selected.clone().unwrap();
    dispatch(
        &mut app,
        Message::Editor(text_editor::Action::Edit(text_editor::Edit::Insert('a'))),
    )
    .await;
    let task = app.update(Message::Create(path));
    press_composer_enter(&mut app).await;
    assert!(app.notice.is_some());
    assert!(
        app.harness
            .as_ref()
            .unwrap()
            .store
            .load_session(&first)
            .unwrap()
            .entries
            .is_empty()
    );
    dispatch(
        &mut app,
        Message::Editor(text_editor::Action::Edit(text_editor::Edit::Insert('b'))),
    )
    .await;
    assert_eq!(app.editor.text(), "a");
    let old_epoch = app.view_epoch;
    drain(&mut app, task).await;
    type_message(&mut app, "other draft").await;
    dispatch(&mut app, Message::Send(first.clone())).await;
    assert!(
        app.selected.is_none(),
        "a stale Enter cannot submit the new session"
    );
    assert_eq!(app.editor.text(), "other draft");
    let offset = app.transcript.offset;
    dispatch(
        &mut app,
        Message::Scroll(
            old_epoch,
            ChatViewport {
                top: 0.,
                offset: 200000.,
                height: 300.,
                content_height: 201000.,
            },
        ),
    )
    .await;
    dispatch(
        &mut app,
        Message::RowSize(old_epoch, ActivityRole::Entry.at(0), 100000.),
    )
    .await;
    assert_eq!(app.transcript.offset, offset);
    dispatch(&mut app, Message::Select(first.clone())).await;
    assert_eq!(app.editor.text(), "a");
    let send = app.update(Message::Send(app.current().unwrap().id.clone()));
    dispatch(&mut app, Message::SaveDraft).await;
    dispatch(
        &mut app,
        Message::Editor(text_editor::Action::Edit(text_editor::Edit::Insert('c'))),
    )
    .await;
    assert_eq!(app.editor.text(), "a");
    drain(&mut app, send).await;
    assert!(app.editor.text().is_empty());
    assert!(
        app.harness
            .as_ref()
            .unwrap()
            .store
            .load_session(&first)
            .unwrap()
            .draft
            .text
            .is_empty()
    );
}

#[tokio::test]
async fn shutdown_waits_for_submission_and_stops_running_agents() {
    let mut app = app();
    let path = app.smoke_dir.clone().unwrap();
    dispatch(&mut app, Message::Create(path)).await;
    dispatch(
        &mut app,
        Message::Editor(text_editor::Action::Edit(text_editor::Edit::Insert('x'))),
    )
    .await;
    let id = app.current().unwrap().id.clone();
    let send = app.update(Message::Send(id.clone()));
    let _ = app.quit();
    assert!(app.close_requested);
    assert!(!app.closing);
    drain(&mut app, send).await;
    assert!(app.closing);
    assert!(app.error.is_none(), "{:?}", app.error);
    let h = app.harness.as_ref().unwrap();
    assert!(h.all().iter().all(|c| !c.is_running()));
    assert_eq!(h.store.load_session(&id).unwrap().entries[0].text, "x");
}

#[tokio::test(start_paused = true)]
async fn change_stream_delivers_pre_subscription_and_coalesced_updates() {
    use iced::futures::StreamExt;
    let mut app = app();
    let path = app.smoke_dir.clone().unwrap();
    stored_session(&mut app, path).await;
    let id = app.selected.clone().unwrap();
    let h = app.harness.as_ref().unwrap().clone();
    h.edit(&id, |s| s.title = "before subscription".into())
        .unwrap();
    let mut stream = updates(&(Updates(h.clone()), app.playback_wake.clone()));
    let event = stream.next().await.unwrap();
    dispatch(&mut app, event).await;
    assert_eq!(app.current().unwrap().title, "before subscription");
    h.edit(&id, |s| s.title = "first change".into()).unwrap();
    let event = stream.next().await.unwrap();
    h.edit(&id, |s| s.title = "latest change while event queued".into())
        .unwrap();
    dispatch(&mut app, event).await;
    assert_eq!(
        app.current().unwrap().title,
        "latest change while event queued"
    );
    let queued = {
        let next = stream.next();
        tokio::pin!(next);
        assert!(iced::futures::poll!(&mut next).is_pending());
        tokio::time::advance(Duration::from_secs(1)).await;
        iced::futures::poll!(&mut next)
    };
    if let std::task::Poll::Ready(Some(event)) = queued {
        dispatch(&mut app, event).await;
    }
    assert!(
        !app.refresh(),
        "unchanged sessions should not be resnapshotted"
    );
    let next = stream.next();
    tokio::pin!(next);
    assert!(iced::futures::poll!(&mut next).is_pending());
    tokio::time::advance(Duration::from_secs(1)).await;
    assert!(
        iced::futures::poll!(&mut next).is_pending(),
        "idle subscription must stay asleep"
    );
}

#[tokio::test]
async fn send_bypasses_another_sessions_filing_wait() {
    let mut app = app();
    let root = app.smoke_dir.clone().unwrap();
    stored_session(&mut app, root.clone()).await;
    let other = app.selected.clone().unwrap();
    stored_session(&mut app, root).await;
    type_message(&mut app, "Send while the other session drains").await;
    let (started, blocked) = tokio::sync::oneshot::channel();
    let (release, wait) = std::sync::mpsc::channel();
    let filing = app.io.run_in([Lane::Family(other)], move || {
        started.send(()).unwrap();
        wait.recv().unwrap();
        Message::External(Ok(()))
    });
    blocked.await.unwrap();
    send_current(&mut app).await;
    assert_eq!(
        app.current().unwrap().entries[0].text,
        "Send while the other session drains"
    );
    release.send(()).unwrap();
    drain(&mut app, filing).await;
}

#[tokio::test]
async fn stop_bypasses_a_blocked_sqlite_write_but_not_its_own_send() {
    let mut app = app();
    let root = app.smoke_dir.clone().unwrap();
    stored_session(&mut app, root.clone()).await;
    let h = app.harness.as_ref().unwrap().clone();
    let other = h.insert(Session::new(root, &app.catalog.settings));
    let owner = h.get(app.selected.as_ref().unwrap()).unwrap();
    type_message(&mut app, "Durably accepted before Stop").await;

    let db = rusqlite::Connection::open(h.store.root().join("sessions.sqlite3")).unwrap();
    db.execute_batch("BEGIN IMMEDIATE").unwrap();
    h.start(&other.id, Settings::default()).unwrap();
    let send = app.update(Message::Send(owner.id.clone()));
    let same_stop = app.update(Message::StopAgent(owner.id.clone()));
    dispatch(&mut app, Message::StopAgent(other.id.clone())).await;
    assert_eq!(other.status(), ConversationStatus::Stopping);
    assert_eq!(
        owner.status(),
        ConversationStatus::Ready,
        "same-family Stop passed Send"
    );
    assert!(h.store.load_session(&owner.id).unwrap().entries.is_empty());

    db.execute_batch("ROLLBACK").unwrap();
    drain(&mut app, Task::batch([send, same_stop])).await;
    settle_turns(&h).await;
    assert_eq!(
        h.store.load_session(&owner.id).unwrap().entries[0].text,
        "Durably accepted before Stop"
    );
}
