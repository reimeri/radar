use super::*;
use radar_core::models::ASTRA;

#[tokio::test]
async fn reopening_a_new_draft_resumes_at_its_last_caret() {
    let mut app = app();
    let root = app.smoke_dir.clone().unwrap();
    app.new_draft.message = "first line\n東京!".into();
    dispatch(&mut app, Message::Create(root.clone())).await;
    assert_eq!(
        app.editor.cursor().position,
        text_editor::Position {
            line: 1,
            column: "東京!".len(),
        }
    );

    dispatch(
        &mut app,
        Message::Editor(text_editor::Action::Move(text_editor::Motion::Left)),
    )
    .await;
    dispatch(&mut app, Message::New).await;
    dispatch(&mut app, Message::Create(root)).await;
    type_message(&mut app, " again").await;
    assert_eq!(app.editor.text(), "first line\n東京 again!");
}

#[tokio::test]
async fn long_pastes_survive_reloading_a_shared_draft() {
    use crate::{attachments::Input, pastes::LINE_LIMIT};
    let mut first = app();
    let root = first.smoke_dir.clone().unwrap();
    dispatch(&mut first, Message::Create(root.clone())).await;
    let a = format!("{}one", "λ\n".repeat(LINE_LIMIT));
    let b = format!("two\n{}", "界\n".repeat(LINE_LIMIT));
    type_message(&mut first, "A: ").await;
    first.apply_composer_input(Input::Text(a.clone()));
    type_message(&mut first, "\nB: ").await;
    first.apply_composer_input(Input::Text(b.clone()));
    type_message(&mut first, "!").await;
    dispatch(&mut first, Message::SaveDraft).await;
    let saved = first
        .harness
        .as_ref()
        .unwrap()
        .store
        .load_new_draft()
        .unwrap();
    let expected = format!("A: {a}\nB: {b}!");
    assert_eq!(saved.message, expected);

    let mut resumed = app();
    resumed.new_draft = saved;
    dispatch(&mut resumed, Message::Create(root)).await;
    assert_eq!(resumed.editor.line_count(), 2);
    dispatch(
        &mut resumed,
        Message::Editor(text_editor::Action::SelectAll),
    )
    .await;
    assert_eq!(resumed.editor.selection(), Some(expected));
}

#[tokio::test]
async fn composer_history_follows_drafts_and_survives_failed_send() {
    let mut app = app();
    let root = app.smoke_dir.clone().unwrap();
    dispatch(&mut app, Message::Create(root.clone())).await;
    let insert = |c| Message::Editor(text_editor::Action::Edit(text_editor::Edit::Insert(c)));
    dispatch(&mut app, insert('λ')).await;
    stored_session(&mut app, root.join("worktrees/missing")).await;
    let id = app.selected.clone().unwrap();
    dispatch(&mut app, insert('界')).await;
    dispatch(&mut app, Message::Create(root.join("other"))).await;
    assert_eq!(app.editor.text(), "λ");
    dispatch(&mut app, Message::ComposerHistory(Direction::Undo)).await;
    assert!(app.editor.is_empty());
    dispatch(&mut app, Message::Select(id)).await;
    assert_eq!(app.editor.text(), "界");
    assert!(app.error.is_none());
    send_current(&mut app).await;
    assert!(app.error.is_some());
    assert!(app.current().unwrap().entries.is_empty());
    assert_eq!(app.editor.text(), "界");
    dispatch(&mut app, Message::ComposerHistory(Direction::Undo)).await;
    assert!(app.editor.is_empty());
    dispatch(&mut app, Message::Create(root)).await;
    dispatch(&mut app, Message::ComposerHistory(Direction::Redo)).await;
    assert_eq!(app.editor.text(), "λ");
    assert_eq!(app.new_draft.message, "λ");
}

#[tokio::test]
async fn image_drafts_survive_navigation_and_storage_and_send_without_text() {
    let mut app = app();
    let root = app.smoke_dir.clone().unwrap();
    let h = app.harness.as_ref().unwrap().clone();
    dispatch(&mut app, Message::Create(root.clone())).await;
    let source = root.join("pasted.png");
    std::fs::write(&source, include_bytes!("../../fixtures/media.png")).unwrap();
    dispatch(
        &mut app,
        Message::Event(iced::Event::Window(window::Event::FileDropped(
            source.clone(),
        ))),
    )
    .await;
    std::fs::remove_file(&source).unwrap();
    let attachments = app.attachments.clone();
    assert_eq!(attachments.len(), 1);
    assert!(
        attachments[0].image().unwrap().path.is_file(),
        "attachment is independent of its source"
    );
    dispatch(&mut app, Message::SaveDraft).await;
    assert_eq!(h.store.load_new_draft().unwrap().attachments, attachments);
    stored_session(&mut app, root.clone()).await;
    let existing = app.selected.clone().unwrap();
    assert!(app.attachments.is_empty());
    dispatch(&mut app, Message::Create(root.clone())).await;
    assert_eq!(app.attachments, attachments);
    let paste = async |app: &mut App| {
        let _ = app.update(Message::Paste);
        let input = crate::attachments::Input::Attachment(attachments[0].clone());
        dispatch(app, Message::AttachmentLoaded(Ok(input))).await;
    };
    let remove = async |app: &mut App| {
        let message = Message::RemoveAttachment(0, app.attachment_epoch);
        dispatch(app, message).await;
    };
    paste(&mut app).await;
    assert_eq!(app.attachments.len(), 2);
    remove(&mut app).await;
    assert_eq!(app.attachments, attachments);
    send_current(&mut app).await;
    assert!(app.attachments.is_empty());
    let saved = h
        .store
        .load_session(app.selected.as_ref().unwrap())
        .unwrap();
    assert_eq!(saved.entries[0].text, "");
    assert!(
        matches!(&saved.entries[0].kind, EntryKind::User { attachments: saved_images, .. } if saved_images == &attachments)
    );
    assert!(h.store.load_new_draft().unwrap().attachments.is_empty());
    dispatch(&mut app, Message::Select(existing.clone())).await;
    paste(&mut app).await;
    dispatch(&mut app, Message::New).await;
    assert_eq!(
        h.store.load_session(&existing).unwrap().draft.attachments,
        attachments
    );
    dispatch(&mut app, Message::Select(existing)).await;
    assert_eq!(app.attachments, attachments);
    remove(&mut app).await;
    dispatch(&mut app, Message::SaveDraft).await;
    assert!(
        h.store
            .load_session(app.selected.as_ref().unwrap())
            .unwrap()
            .draft
            .attachments
            .is_empty()
    );
}

fn pending_image_drops(app: &mut App, root: &Path) -> (PathBuf, Task<Message>, Task<Message>) {
    let png = root.join("first.png");
    let gif = root.join("second.gif");
    std::fs::write(&png, include_bytes!("../../fixtures/media.png")).unwrap();
    std::fs::write(&gif, include_bytes!("../../fixtures/media.gif")).unwrap();
    let drop_file = |path| Message::Event(iced::Event::Window(window::Event::FileDropped(path)));
    let first = app.update(drop_file(png.clone()));
    let second = app.update(drop_file(gif));
    (png, first, second)
}

#[tokio::test]
async fn multiple_file_drops_are_ordered_and_cannot_leak_into_another_session() {
    let mut app = app();
    let root = app.smoke_dir.clone().unwrap();
    stored_session(&mut app, root.clone()).await;
    let id = app.selected.clone();
    let (_, first, second) = pending_image_drops(&mut app, &root);
    type_message(&mut app, "owner draft").await;
    dispatch(&mut app, Message::SaveDraft).await;
    let store = app.harness.as_ref().unwrap().store.clone();
    let id = id.unwrap();
    assert_eq!(store.load_session(&id).unwrap().draft.text, "owner draft");
    send_current(&mut app).await;
    assert!(store.load_session(&id).unwrap().entries.is_empty());
    dispatch(&mut app, Message::Create(root.clone())).await;
    assert!(app.attachments.is_empty());
    dispatch(&mut app, Message::Select(id.clone())).await;
    let switch = app.update(Message::Create(root.clone()));
    drain(&mut app, first).await;
    drain(&mut app, switch).await;
    assert!(app.draft_session.is_some());
    drain(&mut app, second).await;
    assert!(app.attachments.is_empty());
    assert_eq!(
        store
            .load_session(&id)
            .unwrap()
            .draft
            .attachments
            .iter()
            .map(|m| m.image().unwrap().mime.as_str())
            .collect::<Vec<_>>(),
        ["image/png", "image/gif"]
    );
    dispatch(&mut app, Message::Select(id)).await;
    assert!(
        store
            .load_session(app.selected.as_ref().unwrap())
            .unwrap()
            .entries
            .is_empty(),
        "navigation cancelled the waiting send"
    );
    let invalid = root.join("not-an-image.png");
    std::fs::write(&invalid, b"invalid image bytes").unwrap();
    dispatch(
        &mut app,
        Message::Event(iced::Event::Window(window::Event::FileDropped(invalid))),
    )
    .await;
    assert!(app.error.is_some());
    assert_eq!(app.attachments.len(), 2);
}

#[tokio::test]
async fn new_session_draft_follows_projects_but_not_existing_sessions() {
    let mut app = app();
    let second_project = tempfile::tempdir().unwrap();
    let h = app.harness.as_ref().unwrap().clone();
    dispatch(&mut app, Message::Create(PathBuf::from("/project-one"))).await;
    send_current(&mut app).await;
    assert!(app.selected.is_none());
    assert!(h.summaries().is_empty());
    assert!(h.store.load().unwrap().1.is_empty());

    let message = "Investigate λ
Then implement the fix.";
    type_message(&mut app, message).await;
    dispatch(&mut app, Message::SessionModel(ASTRA.id.into())).await;
    dispatch(&mut app, Message::SessionEffort("high".into())).await;
    dispatch(&mut app, Message::Create(second_project.path().into())).await;
    assert_eq!(app.editor.text(), message);
    assert_eq!(app.current().unwrap().model, app.catalog.settings.model);
    assert_eq!(
        app.current().unwrap().effort,
        app.catalog.settings.models[model(&app.catalog.settings.model).unwrap().family].effort
    );
    assert!(h.summaries().is_empty());
    assert!(h.store.load().unwrap().1.is_empty());

    stored_session(&mut app, PathBuf::from("/existing")).await;
    let existing = app.selected.clone().unwrap();
    type_message(&mut app, "Existing conversation follow-up").await;
    dispatch(&mut app, Message::Create(PathBuf::from("/project-three"))).await;
    assert_eq!(app.editor.text(), message);
    dispatch(&mut app, Message::Select(existing)).await;
    assert_eq!(app.editor.text(), "Existing conversation follow-up");
    dispatch(&mut app, Message::New).await;
    assert!(app.current().is_none());
    dispatch(&mut app, Message::Create(second_project.path().into())).await;
    assert_eq!(app.editor.text(), message);
    dispatch(&mut app, Message::SaveDraft).await;
    assert_eq!(h.store.load_new_draft().unwrap(), app.new_draft);

    dispatch(&mut app, Message::SessionEffort("low".into())).await;
    send_current(&mut app).await;
    let id = app.selected.as_ref().unwrap();
    let saved = h.store.load_session(id).unwrap();
    assert_eq!(saved.project, second_project.path());
    assert_eq!(saved.effort, "low");
    let users: Vec<_> = saved
        .entries
        .iter()
        .filter(|e| matches!(e.kind, EntryKind::User { .. }))
        .collect();
    assert_eq!(users.len(), 1);
    assert_eq!(users[0].text, message);
    assert_eq!(h.store.load().unwrap().1.len(), 2);
    assert_eq!(
        h.store.load_new_draft().unwrap(),
        NewSessionDraft::default()
    );
    assert!(app.editor.text().is_empty());
    dispatch(&mut app, Message::Create(PathBuf::from("/project-one"))).await;
    assert!(app.editor.text().is_empty());
}

#[tokio::test]
async fn enter_during_import_sends_the_complete_draft_once() {
    use radar_core::chat_attachment::ChatAttachment;
    let mut app = app();
    let root = app.smoke_dir.clone().unwrap();
    dispatch(&mut app, Message::Create(root.clone())).await;
    let id = app.current().unwrap().id.clone();
    let store = app.harness.as_ref().unwrap().store.clone();
    let (png, first, second) = pending_image_drops(&mut app, &root);

    press_composer_enter(&mut app).await;
    press_composer_enter(&mut app).await;
    drain(&mut app, second).await;
    assert!(store.load().unwrap().1.is_empty());
    dispatch(
        &mut app,
        Message::TextMenu(
            text_menu::Target::Editor(spellcheck::Field::Draft),
            iced::Point::ORIGIN,
        ),
    )
    .await;
    drain(&mut app, first).await;
    assert!(store.load().unwrap().1.is_empty());
    dispatch(&mut app, Message::CloseMenu).await;
    let saved = store.load_session(&id).unwrap();
    let users: Vec<_> = saved
        .entries
        .iter()
        .filter_map(|entry| match &entry.kind {
            EntryKind::User { attachments, .. } => Some(attachments),
            _ => None,
        })
        .collect();
    assert_eq!(users.len(), 1);
    assert_eq!(
        users[0]
            .iter()
            .map(|m| m.image().unwrap().mime.as_str())
            .collect::<Vec<_>>(),
        ["image/png", "image/gif"]
    );
    assert!(app.attachments.is_empty());

    stored_session(&mut app, root.clone()).await;
    let paste_id = app.selected.clone().unwrap();
    type_message(&mut app, "Review: ").await;
    let report = format!("{}end λ", "log line\n".repeat(crate::pastes::LINE_LIMIT));
    let _ = app.update(Message::Paste);
    dispatch(
        &mut app,
        Message::AttachmentLoaded(Ok(crate::attachments::Input::Text(report.clone()))),
    )
    .await;
    stored_session(&mut app, root.clone()).await;
    dispatch(&mut app, Message::Select(paste_id.clone())).await;
    assert_eq!(app.editor.line_count(), 1);
    assert_eq!(app.composer_message().text, format!("Review: {report}"));
    type_message(&mut app, " / ").await;
    let _ = app.update(Message::Paste);
    type_message(&mut app, " next").await;
    press_composer_enter(&mut app).await;
    assert!(store.load_session(&paste_id).unwrap().entries.is_empty());
    dispatch(
        &mut app,
        Message::AttachmentLoaded(Ok(crate::attachments::Input::Text("pasted prompt".into()))),
    )
    .await;
    assert_eq!(
        store.load_session(&paste_id).unwrap().entries[0].text,
        format!("Review: {report} / pasted prompt next")
    );

    stored_session(&mut app, root.clone()).await;
    let cancel_id = app.selected.clone().unwrap();
    let pending = app.update(Message::Event(iced::Event::Window(
        window::Event::FileDropped(png),
    )));
    type_message(&mut app, "before").await;
    press_composer_enter(&mut app).await;
    type_message(&mut app, " edit").await;
    drain(&mut app, pending).await;
    assert!(store.load_session(&cancel_id).unwrap().entries.is_empty());
    assert_eq!(app.editor.text(), "before edit");
    assert_eq!(app.attachments.len(), 1);

    let first_doc = root.join("first.pdf");
    let last_vid = root.join("second.mp4");
    std::fs::write(&first_doc, b"document").unwrap();
    std::fs::write(&last_vid, b"video").unwrap();
    let _ = app.update(Message::Paste);
    type_message(&mut app, " after paths").await;
    let task = app.update(Message::AttachmentPaths(vec![
        first_doc,
        root.join("missing"),
        last_vid,
    ]));
    press_composer_enter(&mut app).await;
    drain(&mut app, task).await;
    assert!(app.error.is_some());
    assert!(store.load_session(&cancel_id).unwrap().entries.is_empty());
    assert_eq!(app.editor.text(), "before edit after paths");
    assert!(matches!(
        &app.attachments[1..],
        [ChatAttachment::File(first), ChatAttachment::File(last)]
            if first.name == "first.pdf" && last.name == "second.mp4"
    ));
}

#[tokio::test]
async fn dropped_file_only_draft_keeps_its_snapshot_and_sends_only_a_reference() {
    use radar_core::chat_attachment::ChatAttachment;
    let mut app = app();
    let root = app.smoke_dir.clone().unwrap();
    let store = app.harness.as_ref().unwrap().store.clone();
    dispatch(&mut app, Message::Create(root.clone())).await;
    let path = root.join("screen recording.mp4");
    let payload = b"\x00\xffnever-inline-this-movie";
    std::fs::write(&path, payload).unwrap();
    dispatch(
        &mut app,
        Message::Event(iced::Event::Window(window::Event::FileDropped(
            path.clone(),
        ))),
    )
    .await;
    std::fs::remove_file(path).unwrap();
    dispatch(&mut app, Message::SaveDraft).await;
    let draft = store.load_new_draft().unwrap();
    let [ChatAttachment::File(file)] = draft.attachments.as_slice() else {
        panic!("expected a saved file attachment")
    };
    assert_eq!(file.name, "screen recording.mp4");
    assert_eq!(file.bytes, payload.len() as u64);
    assert!(file.snapshot.is_absolute());
    assert_eq!(std::fs::read(&file.snapshot).unwrap(), payload);
    let mut content = app.composer_message().content();
    radar_core::media::project(&mut content, false).unwrap();
    let parts = content.as_array().unwrap();
    assert_eq!(parts.len(), 1);
    assert_eq!(parts[0]["type"], "input_text");
    let text = parts[0]["text"].as_str().unwrap();
    assert!(text.contains(&file.name) && text.contains(file.snapshot.to_str().unwrap()));
    assert!(text.contains(&format!("{} bytes", payload.len())));
    assert!(!text.contains("never-inline-this-movie"));

    send_current(&mut app).await;
    let saved = store.load_session(app.selected.as_ref().unwrap()).unwrap();
    assert!(
        matches!(&saved.entries[0].kind, EntryKind::User { attachments, .. } if *attachments == draft.attachments)
    );
    assert!(app.attachments.is_empty());
}
