use super::*;
use crate::ui::notes::{Action, Input};

fn paste(path: &Path, value: &str) -> Message {
    Message::Notes(Action::Edit(
        path.into(),
        Input::Editor(text_editor::Action::Edit(text_editor::Edit::Paste(
            Arc::new(value.into()),
        ))),
    ))
}

#[tokio::test]
async fn project_notes_follow_the_project_not_the_chat_and_flush_on_quit() {
    let mut app = app();
    let root = app.smoke_dir.clone().unwrap();
    let alpha = root.join("alpha");
    let beta = root.join("beta");
    let checkout = root.join("worktree");
    app.catalog
        .worktree_origins
        .insert(checkout.clone(), alpha.clone());
    stored_session(&mut app, checkout).await;
    let other_chat = app.selected.clone().unwrap();
    type_message(&mut app, "unsent worktree chat").await;
    stored_session(&mut app, alpha.clone()).await;
    type_message(&mut app, "unsent chat").await;
    let mut renderer = header_renderer();
    let size = Size::new(app.window_width, app.window_height);
    let mut cache = Default::default();
    drive_ui_messages(
        App::view,
        &mut app,
        &mut renderer,
        &mut cache,
        size,
        vec![Message::Notes(Action::Toggle)],
    )
    .await;
    dispatch(&mut app, paste(&alpha, "λ checklist")).await;
    drive_ui_messages(
        App::view,
        &mut app,
        &mut renderer,
        &mut cache,
        size,
        vec![Message::Select(other_chat)],
    )
    .await;
    let mut ui = iced_runtime::UserInterface::build(app.view(), size, cache, &mut renderer);
    let Message::Event(enter) = footer_key(keyboard::key::Named::Enter) else {
        unreachable!()
    };
    let mut input = vec![];
    ui.update(
        &[enter],
        mouse::Cursor::Unavailable,
        &mut renderer,
        &mut iced::advanced::clipboard::Null,
        &mut input,
    );
    drop(ui);
    for message in input {
        dispatch(&mut app, message).await;
    }
    assert_eq!(app.editor.text(), "unsent worktree chat");
    let save = app.update(Message::Notes(Action::Autosave(
        std::time::Instant::now() + Duration::from_secs(60),
    )));
    dispatch(&mut app, paste(&alpha, "from worktree")).await;
    drain(&mut app, save).await;
    assert_eq!(
        app.harness
            .as_ref()
            .unwrap()
            .store
            .load_project_note(&alpha)
            .unwrap(),
        "λ checklist\n"
    );
    dispatch(&mut app, Message::Create(beta.clone())).await;
    let _pending = app.update(Message::Notes(Action::Edit(beta.clone(), Input::Paste)));
    dispatch(&mut app, paste(&beta, "independent scratchpad")).await;
    let quit = app.quit();
    drain(&mut app, quit).await;
    assert!(app.closing);
    app.smoke_dir = None;
    drop(app);
    let reopened = Store::open(root.clone()).unwrap();
    assert_eq!(
        reopened.load_project_note(&alpha).unwrap(),
        "λ checklist\nfrom worktree"
    );
    assert_eq!(
        reopened.load_project_note(&beta).unwrap(),
        "independent scratchpad"
    );
    assert!(reopened.load_new_draft().unwrap().message.is_empty());
    drop(reopened);
    std::fs::remove_dir_all(root).unwrap();
}

#[tokio::test]
async fn focused_note_word_deletions_are_dirty_and_individually_undoable() {
    let mut app = app();
    let path = app.smoke_dir.clone().unwrap();
    let store = app.harness.as_ref().unwrap().store.clone();
    store
        .save_project_note(&path, "keep café checklist")
        .unwrap();
    stored_session(&mut app, path.clone()).await;
    let mut renderer = header_renderer();
    let size = Size::new(app.window_width, app.window_height);
    let mut cache = Default::default();
    drive_ui_messages(
        App::view,
        &mut app,
        &mut renderer,
        &mut cache,
        size,
        vec![Message::Notes(Action::Toggle)],
    )
    .await;
    dispatch(
        &mut app,
        Message::Notes(Action::Edit(
            path.clone(),
            Input::Editor(text_editor::Action::Move(text_editor::Motion::DocumentEnd)),
        )),
    )
    .await;

    for (ctrl_w, expected) in [(false, "keep café "), (true, "keep ")] {
        let mut ui = iced_runtime::UserInterface::build(app.view(), size, cache, &mut renderer);
        let messages = word_delete_messages(&mut ui, &mut renderer, ctrl_w);
        cache = ui.into_cache();
        for message in messages {
            dispatch(&mut app, message).await;
        }
        assert_eq!(app.notes.unsaved(), [(path.clone(), expected.into())]);
    }
    dispatch(
        &mut app,
        Message::Notes(Action::Edit(path.clone(), Input::History(Direction::Undo))),
    )
    .await;
    assert_eq!(app.notes.unsaved(), [(path, "keep café ".into())]);
}

#[tokio::test]
async fn note_spelling_is_independent_of_chat_and_corrections_are_saved_and_undoable() {
    let mut app = app();
    let path = app.smoke_dir.clone().unwrap();
    let store = app.harness.as_ref().unwrap().store.clone();
    store.save_project_note(&path, "recieve reply").unwrap();
    stored_session(&mut app, path.clone()).await;
    app.spellcheck = spellcheck::tests::pair(&path, "fixture", "2\nreceive\nreply\n");
    app.catalog.settings.spellcheck.enabled = true;
    app.catalog.settings.spellcheck.language = "fixture".into();

    redraw_editors(&mut app, None).await;
    type_message(&mut app, "reply recieve").await;
    dispatch(&mut app, Message::Notes(Action::Toggle)).await;
    redraw_editors(&mut app, None).await;
    assert!(app.spellcheck.draft.marks.is_empty());
    assert!(!app.spellcheck.notes.marks.is_empty());
    for input in [
        Input::Editor(text_editor::Action::Edit(text_editor::Edit::Backspace)),
        Input::DeletePreviousWord,
    ] {
        dispatch(&mut app, Message::Notes(Action::Edit(path.clone(), input))).await;
        assert!(app.notes.unsaved().is_empty());
    }
    redraw_editors(&mut app, Some(spellcheck::Field::Draft)).await;
    let target = spellcheck::Target {
        revision: app.spellcheck.notes.revision(),
        mark: spellcheck::Mark {
            line: 0,
            bytes: 0..7,
        },
    };
    dispatch(
        &mut app,
        Message::SpellingMenu(target.clone(), iced::Point::ORIGIN),
    )
    .await;
    let Some(ContextMenu::At(MenuTarget::Spelling(_, Some(words)), _)) = &app.context_menu else {
        panic!("missing note spelling suggestions")
    };
    let choice = words.iter().position(|word| word == "receive").unwrap();
    dispatch(&mut app, Message::CorrectSpelling(target, choice)).await;
    redraw_editors(&mut app, Some(spellcheck::Field::Notes)).await;
    assert!(app.spellcheck.notes.marks.is_empty());
    assert_eq!(app.editor.text(), "reply recieve");
    assert_eq!(
        app.spellcheck.draft.marks,
        [spellcheck::Mark {
            line: 0,
            bytes: 6..13
        }]
    );
    dispatch(
        &mut app,
        Message::Notes(Action::Autosave(
            std::time::Instant::now() + Duration::from_secs(60),
        )),
    )
    .await;
    assert_eq!(store.load_project_note(&path).unwrap(), "receive reply");

    dispatch(
        &mut app,
        Message::Notes(Action::Edit(path.clone(), Input::History(Direction::Undo))),
    )
    .await;
    assert_eq!(app.notes.unsaved(), [(path, "recieve reply".into())]);
    redraw_editors(&mut app, Some(spellcheck::Field::Draft)).await;
    assert!(app.spellcheck.notes.marks.is_empty());
    redraw_editors(&mut app, Some(spellcheck::Field::Notes)).await;
    assert_eq!(
        app.spellcheck.notes.marks,
        [spellcheck::Mark {
            line: 0,
            bytes: 0..7
        }]
    );
}

#[tokio::test]
async fn closing_clean_notes_reloads_on_next_visit() {
    let mut app = app();
    let path = app.smoke_dir.clone().unwrap();
    let store = app.harness.as_ref().unwrap().store.clone();
    store.save_project_note(&path, "original").unwrap();
    stored_session(&mut app, path.clone()).await;
    dispatch(&mut app, Message::Notes(Action::Toggle)).await;
    dispatch(&mut app, Message::CloseRightPanel).await;

    store.save_project_note(&path, "updated elsewhere").unwrap();
    dispatch(&mut app, Message::Notes(Action::Toggle)).await;
    dispatch(
        &mut app,
        Message::Notes(Action::Edit(
            path.clone(),
            Input::Editor(text_editor::Action::Move(text_editor::Motion::DocumentEnd)),
        )),
    )
    .await;
    dispatch(&mut app, paste(&path, "!")).await;
    dispatch(&mut app, Message::CloseRightPanel).await;
    assert_eq!(
        store.load_project_note(&path).unwrap(),
        "updated elsewhere!"
    );
}
