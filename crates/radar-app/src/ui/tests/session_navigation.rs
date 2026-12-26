use super::*;
use radar_core::models::{ASTRA, LUNA};

#[tokio::test]
async fn deleting_populated_session_then_opening_draft_clears_transcript() {
    let mut app = app();
    let path = app.smoke_dir.clone().unwrap();
    stored_session(&mut app, path.clone()).await;
    let id = app.selected.clone().unwrap();
    app.harness
        .as_ref()
        .unwrap()
        .edit(&id, |s| {
            s.entries.push(user_entry("Old message"));
        })
        .unwrap();
    dispatch(&mut app, Message::Changed).await;
    assert!(chat_text(&app).contains("Old message"));
    dispatch(&mut app, Message::Delete(id)).await;
    dispatch(&mut app, Message::Confirm).await;
    dispatch(&mut app, Message::Create(path.clone())).await;
    let draft = chat_text(&app);
    assert!(!draft.contains("Old message"));
    assert_eq!(app.current().unwrap().project, path);
}

#[tokio::test]
async fn child_navigation_preserves_parent_draft_scroll_and_disables_child_edits() {
    use radar_core::agent::subagents::{Child, Profile};
    let mut app = app();
    let path = app.smoke_dir.clone().unwrap();
    stored_session(&mut app, path.clone()).await;
    let parent = app.selected.clone().unwrap();
    let h = app.harness.as_ref().unwrap().clone();
    h.edit(&parent, |s| {
        s.title = "Parent task".into();
        for n in 0..60 {
            s.entries.push(Entry::new(
                EntryKind::Reply { final_at: None },
                format!("Historical parent message {n}"),
            ));
        }
    })
    .unwrap();
    dispatch(&mut app, Message::Changed).await;
    type_message(&mut app, "Keep this unsent parent draft λ").await;
    let epoch = app.view_epoch;
    dispatch(
        &mut app,
        Message::Scroll(
            epoch,
            ChatViewport {
                top: 0.,
                offset: 437.,
                height: 300.,
                content_height: 1437.,
            },
        ),
    )
    .await;
    let parent_offset = app.transcript.offset;

    let mut child = Session::new(path, &app.catalog.settings);
    child.child = Some(Child {
        parent_id: parent.clone(),
        profile: Profile::Explore,
    });
    child.title = "Inspect cancellation".into();
    child.model = ASTRA.id.into();
    child.effort = "max".into();
    child.entries.push(user_entry("Inspect without edits"));
    child.entries.push(Entry::new(
        EntryKind::Reply { final_at: None },
        "Final inspection result",
    ));
    let child_id = child.id.clone();
    h.store.save_session(&child).unwrap();
    h.insert(child);

    dispatch(&mut app, Message::Select(child_id.clone())).await;
    assert_eq!(app.parent_id(), Some(parent.as_str()));
    let visible = |id: &str| {
        app.sidebar_rows
            .iter()
            .any(|row| matches!(row, SidebarRow::Session(i, _) if app.sessions[*i].id == id))
    };
    assert!(visible(&parent));
    assert!(!visible(&child_id));
    assert_eq!(
        h.store.load_session(&parent).unwrap().draft.text,
        "Keep this unsent parent draft λ"
    );

    let original = app.current().unwrap().clone();
    type_message(&mut app, "Forbidden direct child edit").await;
    dispatch(&mut app, Message::SessionModel(LUNA.id.into())).await;
    send_current(&mut app).await;
    assert!(app.editor.text().is_empty());
    assert_eq!(app.current().unwrap().model, original.model);
    assert_eq!(app.current().unwrap().entries.len(), original.entries.len());

    dispatch(&mut app, Message::Select(parent.clone())).await;
    assert_eq!(app.editor.text(), "Keep this unsent parent draft λ");
    assert!(!app.auto_scroll);
    assert_eq!(app.transcript.offset, parent_offset);

    dispatch(&mut app, Message::Select(child_id.clone())).await;
    dispatch(&mut app, Message::Delete(parent)).await;
    dispatch(&mut app, Message::Confirm).await;
    assert!(app.selected.is_none());
    assert!(app.current().is_none());
    assert!(h.store.load_session(&child_id).is_err());
}

#[tokio::test]
async fn failed_switch_refreshes_the_retained_session_after_a_missed_update() {
    let mut app = app();
    let root = app.smoke_dir.clone().unwrap();
    stored_session(&mut app, root).await;
    let id = app.selected.clone().unwrap();
    type_message(&mut app, "unsent").await;
    let switch = app.update(Message::Select(radar_core::store::id()));
    app.harness
        .as_ref()
        .unwrap()
        .edit(&id, |s| {
            s.entries.push(Entry::new(
                EntryKind::Reply { final_at: None },
                "Updated reply",
            ));
        })
        .unwrap();
    dispatch(&mut app, Message::Changed).await;
    drain(&mut app, switch).await;
    assert!(app.error.is_some());
    assert_eq!(app.selected.as_ref(), Some(&id));
    assert_eq!(app.current().unwrap().entries[0].text, "Updated reply");
    assert_eq!(app.editor.text(), "unsent");
}

#[tokio::test]
async fn clean_cold_switch_does_not_wait_for_a_database_writer() {
    use iced::futures::StreamExt;
    let mut app = app();
    let store = app.harness.as_ref().unwrap().store.clone();
    let root = app.smoke_dir.clone().unwrap();
    let outgoing = Session::new(root.clone(), &app.catalog.settings);
    let mut incoming = Session::new(root, &app.catalog.settings);
    incoming.set_draft("destination draft".into());
    incoming.unchecked_completion = true;
    store.save_session(&outgoing).unwrap();
    store.save_session(&incoming).unwrap();
    dispatch(&mut app, Message::Select(outgoing.id)).await;

    let writer = rusqlite::Connection::open(store.root().join("sessions.sqlite3")).unwrap();
    writer.execute_batch("BEGIN IMMEDIATE").unwrap();
    let pending = app.update(Message::Select(incoming.id.clone()));
    let mut actions = iced_runtime::task::into_stream(pending).unwrap();
    let mut followups = Vec::new();
    let mut selected = false;
    while let Some(action) = actions.next().await {
        if let iced_runtime::Action::Output(message) = action {
            selected |= matches!(message, Message::Selected(_));
            followups.push(app.update(message));
            if selected {
                break;
            }
        }
    }
    assert!(selected);
    assert_eq!(app.selected.as_ref(), Some(&incoming.id), "{:?}", app.error);
    assert_eq!(app.editor.text(), "destination draft");

    writer.execute_batch("ROLLBACK").unwrap();
    drain(&mut app, Task::batch(followups)).await;
    assert!(
        !store
            .load_session(&incoming.id)
            .unwrap()
            .unchecked_completion
    );
    assert!(app.error.is_none(), "{:?}", app.error);
}

#[tokio::test]
async fn unrelated_composer_is_usable_while_send_waits_for_storage() {
    for new in [false, true] {
        let mut app = app();
        let store = app.harness.as_ref().unwrap().store.clone();
        let root = app.smoke_dir.clone().unwrap();
        stored_session(&mut app, root.clone()).await;
        let second = app.selected.clone().unwrap();
        if new {
            dispatch(&mut app, Message::Create(root)).await;
        } else {
            stored_session(&mut app, root).await;
        }
        let first = app.current().unwrap().id.clone();
        type_message(&mut app, "send before switching").await;

        let writer = rusqlite::Connection::open(store.root().join("sessions.sqlite3")).unwrap();
        writer.execute_batch("BEGIN IMMEDIATE").unwrap();
        let send_task = app.update(Message::Send(first.clone()));
        dispatch(&mut app, Message::Select(second.clone())).await;
        assert_eq!(app.selected.as_ref(), Some(&second));
        type_message(&mut app, "unrelated draft").await;
        assert_eq!(app.editor.text(), "unrelated draft");
        writer.execute_batch("ROLLBACK").unwrap();
        drain(&mut app, send_task).await;

        assert_eq!(app.selected.as_ref(), Some(&second));
        assert_eq!(app.editor.text(), "unrelated draft");
        dispatch(&mut app, Message::Select(first.clone())).await;
        assert!(app.editor.is_empty());
        assert_eq!(
            store.load_session(&second).unwrap().draft.text,
            "unrelated draft"
        );
        assert!(store.load_new_draft().unwrap().message.is_empty());
        assert_eq!(
            store.load_session(&first).unwrap().entries[0].text,
            "send before switching"
        );
        assert!(app.error.is_none(), "{:?}", app.error);
    }
}

#[tokio::test]
async fn failed_offscreen_send_restores_only_the_original_draft() {
    let mut app = app();
    let root = app.smoke_dir.clone().unwrap();
    stored_session(&mut app, root.clone()).await;
    let other = app.selected.clone().unwrap();
    stored_session(&mut app, root.join("worktrees/missing")).await;
    let owner = app.selected.clone().unwrap();
    type_message(&mut app, "retry after restoring checkout").await;
    let send = app.update(Message::Send(owner.clone()));
    dispatch(&mut app, Message::Select(other)).await;
    type_message(&mut app, "keep this").await;
    drain(&mut app, send).await;
    assert!(app.error.is_some());
    assert_eq!(app.editor.text(), "keep this");
    send_current(&mut app).await;
    assert!(app.error.is_some());
    assert_eq!(app.current().unwrap().entries[0].text, "keep this");
    dispatch(&mut app, Message::Select(owner)).await;
    assert_eq!(app.editor.text(), "retry after restoring checkout");
    assert!(app.current().unwrap().entries.is_empty());
}

#[tokio::test]
async fn failed_first_send_during_navigation_saves_the_shared_draft() {
    let mut app = app();
    let root = app.smoke_dir.clone().unwrap();
    stored_session(&mut app, root.clone()).await;
    let other = app.selected.clone().unwrap();
    dispatch(&mut app, Message::Create(root.join("worktrees/missing"))).await;
    type_message(&mut app, "new draft").await;
    let send = app.update(Message::Send(app.current().unwrap().id.clone()));
    let switch = app.update(Message::Select(other));
    drain(&mut app, send).await;
    drain(&mut app, switch).await;
    assert!(app.error.is_some());
    assert!(app.editor.is_empty());
    let store = &app.harness.as_ref().unwrap().store;
    assert_eq!(store.load_new_draft().unwrap().message, "new draft");
}
