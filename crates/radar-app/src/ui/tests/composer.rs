use super::*;

#[tokio::test]
async fn session_row_press_and_pending_load_keep_the_composer_focused() {
    use iced::advanced::widget::{Id, operation::focusable};
    use iced::futures::StreamExt;
    use iced_runtime::{UserInterface, user_interface::Cache};

    let mut app = app();
    let project = app.smoke_dir.clone().unwrap();
    stored_session(&mut app, project.clone()).await;
    let target = app.selected.clone().unwrap();
    app.harness
        .as_ref()
        .unwrap()
        .edit(&target, |s| {
            s.title = "Destination".into();
            s.set_draft("incoming draft".into());
        })
        .unwrap();
    stored_session(&mut app, project).await;
    let outgoing = app.selected.clone().unwrap();
    type_message(&mut app, "outgoing draft").await;

    let mut renderer = header_renderer();
    let size = iced::Size::new(app.window_width, app.window_height);
    let mut ui = UserInterface::build(app.view(), size, Cache::new(), &mut renderer);
    ui.operate(&renderer, &mut focusable::focus("composer".into()));
    let mut bounds = UiBounds::default();
    ui.operate(&renderer, &mut bounds);
    let messages = click_at(&mut ui, &mut renderer, bounds.label("Destination").center());
    let mut bounds = UiBounds::default();
    ui.operate(&renderer, &mut bounds);
    assert_eq!(bounds.focused, Some(Id::new("composer")));
    let cache = ui.into_cache();
    let [select @ Message::Select(id)] = messages.as_slice() else {
        panic!("expected a row selection: {messages:?}");
    };
    assert_eq!(id, &target);
    let pending = app.update(select.clone());
    let mut actions = iced_runtime::task::into_stream(pending).unwrap();
    let selected = loop {
        if let iced_runtime::Action::Output(message @ Message::Selected(_)) =
            actions.next().await.unwrap()
        {
            break message;
        }
    };
    dispatch(&mut app, Message::Changed).await;
    assert_eq!(app.current().unwrap().id, outgoing);
    assert_eq!(app.editor.text(), "outgoing draft");
    let mut ui = UserInterface::build(app.view(), size, cache, &mut renderer);
    let mut bounds = UiBounds::default();
    ui.operate(&renderer, &mut bounds);
    assert_eq!(bounds.focused, Some(Id::new("composer")));
    let cache = ui.into_cache();
    dispatch(&mut app, selected).await;
    assert_eq!(app.editor.text(), "incoming draft");
    let mut ui = UserInterface::build(app.view(), size, cache, &mut renderer);
    let mut bounds = UiBounds::default();
    ui.operate(&renderer, &mut bounds);
    assert_eq!(bounds.focused, Some(Id::new("composer")));
    drop(ui);

    let mut ui = UserInterface::build(app.view(), size, Cache::new(), &mut renderer);
    let mut bounds = UiBounds::default();
    ui.operate(&renderer, &mut bounds);
    let messages = click_at(&mut ui, &mut renderer, bounds.label("Destination").center());
    assert!(matches!(messages.as_slice(), [Message::Select(id)] if id == &target));
    let mut bounds = UiBounds::default();
    ui.operate(&renderer, &mut bounds);
    assert_eq!(bounds.focused, None);
}

#[tokio::test]
async fn dictating_composer_keeps_a_scrollable_read_only_draft_and_resumes_at_the_caret() {
    let mut app = app();
    let root = app.smoke_dir.clone().unwrap();
    dispatch(&mut app, Message::Create(root)).await;
    dispatch(&mut app, Message::Account(Some("fixture".into()))).await;
    let prefix = "A line of context\n".repeat(COMPOSER_MAX_LINES + 3);
    let draft = format!("{prefix}Fix !");
    type_message(&mut app, &draft).await;
    dispatch(
        &mut app,
        Message::Editor(text_editor::Action::Move(text_editor::Motion::Left)),
    )
    .await;

    let mut renderer = header_renderer();
    let size = Size::new(720., 480.);
    let mut cache = Default::default();
    drive_ui_messages(
        App::center,
        &mut app,
        &mut renderer,
        &mut cache,
        size,
        vec![Message::FocusComposer],
    )
    .await;
    let idle = ui_bounds(app.center(), size).composer.unwrap();
    let owner = app.current().unwrap().id.clone();
    let _capture = app.update(Message::Dictate(dictation::Target::Composer(owner)));
    let commit = |text: &str| {
        iced::Event::InputMethod(iced::advanced::input_method::Event::Commit(text.into()))
    };
    let wheel = iced::Event::Mouse(mouse::Event::WheelScrolled {
        delta: mouse::ScrollDelta::Lines { x: 0., y: 1. },
    });
    let scroll_line = |app: &App| {
        app.editor
            .with_editor(|editor| editor.buffer().scroll().line)
    };
    let before = scroll_line(&app);
    for (events, next) in [
        (
            vec![commit("ignored"), wheel],
            Some(Message::FinishDictation),
        ),
        (vec![], Some(footer_key(keyboard::key::Named::Escape))),
        (vec![commit("this")], None),
    ] {
        assert_eq!(app.composer_dictation().is_some(), next.is_some());
        let mut ui = iced_runtime::UserInterface::build(app.center(), size, cache, &mut renderer);
        let mut bounds = UiBounds::default();
        ui.operate(&renderer, &mut bounds);
        assert!(bounds.focused.is_some());
        let draft_bounds = bounds.composer.unwrap();
        assert!(
            ((draft_bounds.y + draft_bounds.height) - (idle.y + idle.height)).abs() < 2.,
            "dictation moved the bottom of the draft"
        );
        assert_eq!(app.editor.text(), draft);
        if next.is_none() {
            assert!(scroll_line(&app) < before);
        }
        let mut messages = vec![];
        ui.update(
            &events,
            mouse::Cursor::Available(draft_bounds.center()),
            &mut renderer,
            &mut iced::advanced::clipboard::Null,
            &mut messages,
        );
        cache = ui.into_cache();
        messages.extend(next);
        drive_ui_messages(
            App::center,
            &mut app,
            &mut renderer,
            &mut cache,
            size,
            messages,
        )
        .await;
    }
    assert_eq!(app.editor.text(), format!("{prefix}Fix this!"));
}

#[tokio::test]
async fn image_paste_preserves_composer_focus_across_attachment_changes() {
    use iced::advanced::widget::operation::focusable;
    use iced_runtime::{UserInterface, user_interface::Cache};

    let mut app = app();
    let root = app.smoke_dir.clone().unwrap();
    dispatch(&mut app, Message::Create(root.clone())).await;
    let image = radar_core::media::MediaStore::new(root.join("focus-images"))
        .image(include_bytes!("../../fixtures/media.png"))
        .unwrap();
    let mut renderer = header_renderer();
    let size = iced::Size::new(930., 800.);
    let mut ui = UserInterface::build(app.center(), size, Cache::new(), &mut renderer);
    ui.operate(&renderer, &mut focusable::focus("composer".into()));
    let mut cache = ui.into_cache();

    let mut expected = String::new();
    for (change, keys) in ["@x ", "y", "z", "w"].into_iter().enumerate() {
        match change {
            0 | 1 => {
                paste_image(&mut app, &image).await;
            }
            _ => {
                let msg = Message::RemoveAttachment(0, app.attachment_epoch);
                dispatch(&mut app, msg).await
            }
        }
        assert_eq!(app.attachments.len(), [1, 2, 1, 0][change]);
        for ch in keys.chars() {
            let mut ui = UserInterface::build(app.center(), size, cache, &mut renderer);
            let mut messages = Vec::new();
            ui.update(
                &[iced::Event::Keyboard(keyboard::Event::KeyPressed {
                    key: keyboard::Key::Character(ch.to_string().into()),
                    modified_key: keyboard::Key::Character(ch.to_string().into()),
                    physical_key: keyboard::key::Physical::Unidentified(
                        keyboard::key::NativeCode::Unidentified,
                    ),
                    location: keyboard::Location::Standard,
                    modifiers: keyboard::Modifiers::empty(),
                    text: Some(ch.to_string().into()),
                    repeat: false,
                })],
                mouse::Cursor::Unavailable,
                &mut renderer,
                &mut iced::advanced::clipboard::Null,
                &mut messages,
            );
            cache = ui.into_cache();
            for message in messages {
                dispatch(&mut app, message).await;
            }
            expected.push(ch);
            assert_eq!(app.editor.text(), expected);
            assert_eq!(app.file_completion.is_open(), matches!(ch, '@' | 'x'));
        }
    }
}

fn composer_tab(
    owner: &str,
    modifiers: keyboard::Modifiers,
    prediction: Option<&Prediction>,
) -> Message {
    let key = keyboard::Key::Named(keyboard::key::Named::Tab);
    let Some(text_editor::Binding::Custom(message)) = composer_key_binding(
        owner,
        prediction,
        text_editor::KeyPress {
            key: key.clone(),
            modified_key: key,
            physical_key: keyboard::key::Physical::Code(keyboard::key::Code::Tab),
            modifiers,
            text: None,
            status: text_editor::Status::Focused { is_hovered: false },
        },
    ) else {
        panic!("expected composer Tab binding")
    };
    message
}

#[tokio::test]
async fn tab_inserts_only_a_current_prediction_into_an_empty_draft() {
    let mut app = app();
    let root = app.smoke_dir.clone().unwrap();
    stored_session(&mut app, root).await;
    let id = app.current().unwrap().id.clone();
    let prediction = Prediction {
        text: Arc::new("Check the parser λ".into()),
        cancel: CancellationToken::new(),
    };
    let tab = |owner: &str| composer_tab(owner, keyboard::Modifiers::NONE, Some(&prediction));
    dispatch(&mut app, tab("another session")).await;
    assert!(app.editor.is_empty());
    dispatch(&mut app, tab(&id)).await;
    assert_eq!(app.composer_message().text, *prediction.text);
    assert!(app.current().unwrap().entries.is_empty());
    dispatch(&mut app, Message::ComposerHistory(Direction::Undo)).await;
    assert!(app.editor.is_empty());

    type_message(&mut app, "My draft").await;
    dispatch(&mut app, tab(&id)).await;
    assert_eq!(app.editor.text(), "My draft");
    dispatch(&mut app, Message::ComposerHistory(Direction::Undo)).await;
    assert!(app.editor.is_empty());
    let pending = tab(&id);
    prediction.cancel.cancel();
    dispatch(&mut app, pending).await;
    assert!(app.editor.is_empty());
}

#[tokio::test]
async fn composer_tabs_indent_at_caret_or_across_selection_as_one_edit() {
    use text_editor::{Cursor, Position};

    let tab = |modifiers| composer_tab("fixture", modifiers, None);
    let mut app = app();
    let root = app.smoke_dir.clone().unwrap();
    dispatch(&mut app, Message::Create(root)).await;
    let original = "  λ z\r\n\t界\n\nlast";
    app.editor = text_editor::Content::with_text(original);
    let pos = |line, column| Position { line, column };
    app.editor.move_to(Cursor {
        position: pos(0, "  λ ".len()),
        selection: None,
    });
    dispatch(&mut app, tab(keyboard::Modifiers::NONE)).await;
    assert_eq!(app.new_draft.message, "  λ     z\r\n\t界\n\nlast");
    assert_eq!(app.editor.cursor().position, pos(0, "  λ     ".len()));
    dispatch(&mut app, Message::ComposerHistory(Direction::Undo)).await;

    let selected = Cursor {
        position: pos(0, 1),
        selection: Some(pos(3, 0)),
    };
    app.editor.move_to(selected);
    dispatch(&mut app, tab(keyboard::Modifiers::NONE)).await;
    assert_eq!(app.editor.text(), "      λ z\r\n    \t界\n    \nlast");
    assert_eq!(
        app.editor.cursor(),
        Cursor {
            position: pos(0, 5),
            ..selected
        }
    );
    dispatch(&mut app, tab(keyboard::Modifiers::SHIFT)).await;
    assert_eq!(app.editor.text(), original);
    assert_eq!(app.editor.cursor(), selected);
    dispatch(&mut app, tab(keyboard::Modifiers::SHIFT)).await;
    assert_eq!(app.editor.text(), "λ z\r\n界\n\nlast");
    assert_eq!(
        app.editor.cursor(),
        Cursor {
            position: pos(0, 0),
            ..selected
        }
    );
    dispatch(&mut app, Message::ComposerHistory(Direction::Undo)).await;
    assert_eq!(app.editor.text(), original);
    assert_eq!(app.editor.cursor(), selected);
}

#[tokio::test]
async fn slash_picker_completes_without_sending_and_only_exact_compact_is_local() {
    let mut app = app();
    let root = app.smoke_dir.clone().unwrap();
    stored_session(&mut app, root).await;
    type_message(&mut app, "/com").await;
    assert!(app.file_completion.is_open());
    let accept = app.file_completion.accept_selected();
    dispatch(&mut app, Message::FileCompletion(accept)).await;
    assert_eq!(app.editor.text(), "/compact");
    assert!(!app.file_completion.is_open());
    assert!(app.current().unwrap().entries.is_empty());
    send_current(&mut app).await;
    assert!(app.error.is_some());
    assert!(app.current().unwrap().entries.is_empty());
    assert_eq!(app.editor.text(), "/compact");

    type_message(&mut app, "\n/tmp/notes").await;
    send_current(&mut app).await;
    let entry = &app.current().unwrap().entries[0];
    assert!(matches!(entry.kind, EntryKind::User { .. }));
    assert_eq!(entry.text, "/compact\n/tmp/notes");
}

#[tokio::test]
async fn completed_tag_for_a_deleted_file_sends_as_authored_text() {
    use iced::futures::{StreamExt, stream};
    use iced_runtime::futures::subscription;
    let mut app = app();
    let root = app.smoke_dir.clone().unwrap();
    std::fs::write(root.join("source notes.md"), "tagged contents").unwrap();
    dispatch(&mut app, Message::Create(root.clone())).await;
    let enter_before_rebuild = composer_enter(&app);
    type_message(&mut app, "Compare @source").await;
    dispatch(&mut app, enter_before_rebuild).await;
    assert_eq!(app.editor.text(), "Compare @source");
    assert!(app.notice.is_some());
    assert!(app.current().unwrap().entries.is_empty());

    let mut messages = stream::select_all(
        subscription::into_recipes(app.file_completion.subscription())
            .into_iter()
            .map(|recipe| recipe.stream(stream::pending().boxed())),
    );
    loop {
        let message = messages.next().await.unwrap();
        let ready = matches!(&message, crate::file_completion::Message::Results(r)
            if r.phase != radar_core::file_index::SearchPhase::Pending
                && r.paths.contains(&"@\"source notes.md\"".to_owned()));
        dispatch(&mut app, Message::FileCompletion(message)).await;
        if ready && app.file_completion.is_open() {
            break;
        }
    }
    press_composer_enter(&mut app).await;
    assert_eq!(app.editor.text(), "Compare @\"source notes.md\"");
    assert!(!app.file_completion.is_open());

    dispatch(&mut app, Message::ComposerHistory(Direction::Undo)).await;
    assert_eq!(app.editor.text(), "Compare @source");
    dispatch(&mut app, Message::ComposerHistory(Direction::Redo)).await;
    assert_eq!(app.editor.text(), "Compare @\"source notes.md\"");
    type_message(&mut app, " ").await;
    let draft = app.editor.text();

    std::fs::remove_file(root.join("source notes.md")).unwrap();
    send_current(&mut app).await;
    dispatch(&mut app, Message::ComposerHistory(Direction::Undo)).await;
    assert!(app.editor.text().is_empty());
    let saved = app
        .harness
        .as_ref()
        .unwrap()
        .store
        .load_session(app.selected.as_ref().unwrap())
        .unwrap();
    assert_eq!(saved.entries[0].text, draft);
    let EntryKind::User {
        tagged_files: files,
        ..
    } = &saved.entries[0].kind
    else {
        panic!("user entry")
    };
    assert!(files.is_empty());
}

#[test]
fn composer_grows_and_shrinks_within_its_configured_limits() {
    use iced::advanced::{layout, widget::Tree};

    let mut app = app();
    let renderer = header_renderer();
    let measure = |app: &App, width| {
        let mut editor = app.composer_editor("fixture", false);
        let mut tree = Tree::new(editor.as_widget());
        editor
            .as_widget_mut()
            .layout(
                &mut tree,
                &renderer,
                &layout::Limits::new(iced::Size::ZERO, iced::Size::new(width, f32::INFINITY)),
            )
            .size()
            .height
    };
    for font_size in [app.catalog.settings.font_size, 20.] {
        app.catalog.settings.font_size = font_size;
        app.editor = text_editor::Content::new();
        let min_height = measure(&app, 400.);
        assert!(min_height > 0.);
        let overflow_lines = COMPOSER_MAX_LINES + 7;
        let mut previous = min_height;
        let mut max_height = min_height;
        for lines in [
            0,
            1,
            COMPOSER_MIN_LINES,
            COMPOSER_MIN_LINES + 1,
            COMPOSER_MAX_LINES - 1,
            COMPOSER_MAX_LINES,
            overflow_lines,
        ] {
            let value = vec!["line"; lines].join("\n");
            app.editor = text_editor::Content::with_text(&value);
            let h = measure(&app, 400.);
            assert!(
                h >= previous,
                "height shrank from {previous} to {h} at {lines} lines"
            );
            if lines <= COMPOSER_MIN_LINES {
                assert!((h - min_height).abs() < 1.);
            }
            if lines == COMPOSER_MAX_LINES {
                max_height = h;
                if COMPOSER_MAX_LINES > COMPOSER_MIN_LINES {
                    assert!(max_height > min_height);
                }
            }
            if lines == overflow_lines {
                assert!((h - max_height).abs() < 1.);
            }
            previous = h;
        }
        app.editor
            .perform(text_editor::Action::Move(text_editor::Motion::DocumentEnd));
        assert_eq!(app.editor.line_count(), overflow_lines);
        app.editor.perform(text_editor::Action::Select(
            text_editor::Motion::DocumentStart,
        ));
        app.editor
            .perform(text_editor::Action::Edit(text_editor::Edit::Backspace));
        assert!(app.editor.is_empty());
        assert!((measure(&app, 400.) - min_height).abs() < 1.);

        let wrapped = "Words that wrap naturally. ".repeat(8);
        app.editor = text_editor::Content::with_text(&wrapped);
        let height = measure(&app, 400.);
        let narrow = measure(&app, 100.);
        let wide = measure(&app, wrapped.chars().count() as f32 * font_size);
        if COMPOSER_MAX_LINES > COMPOSER_MIN_LINES {
            assert!(
                narrow > wide,
                "wrapping grows the composer when its limits allow growth"
            );
        }
        assert!(
            min_height <= wide && wide <= height && height <= narrow && narrow <= max_height + 1.
        );
        assert_eq!(app.editor.text(), wrapped);
    }
}

#[tokio::test]
async fn text_fields_delete_words_or_selection_with_both_shortcuts() {
    use iced::advanced::widget::operation::{focusable, text_input as input};
    let mut renderer = header_renderer();
    for ctrl_w in [false, true] {
        for (value, start, end, expected) in [
            ("prefix foo/bar tail", 14, 14, "prefix foo/ tail"),
            ("prefix foo/ tail", 11, 11, "prefix foo tail"),
            ("אחד שני שלישי", 8, 8, "אחד שלישי"),
            ("keep cafe\u{301}  tail", 11, 11, "keep tail"),
            ("prefix foobar tail", 9, 11, "prefix foar tail"),
            ("unchanged", 0, 0, "unchanged"),
        ] {
            let view = pointer_input(
                text_input("", value)
                    .id("field")
                    .on_input(Message::Search)
                    .into(),
                false,
                Default::default(),
            );
            let mut ui = iced_runtime::UserInterface::build(
                view,
                iced::Size::new(400., 40.),
                iced_runtime::user_interface::Cache::new(),
                &mut renderer,
            );
            ui.operate(&renderer, &mut focusable::focus("field".into()));
            ui.operate(
                &renderer,
                &mut input::select_range("field".into(), start, end),
            );
            let messages = word_delete_messages(&mut ui, &mut renderer, ctrl_w);
            assert!(
                matches!(messages.as_slice(), [Message::Search(text)] if text == expected),
                "Ctrl+{} on {value:?}: {messages:?}",
                if ctrl_w { "W" } else { "Backspace" }
            );
        }
    }

    let mut app = app();
    let root = app.smoke_dir.clone().unwrap();
    stored_session(&mut app, root).await;
    for (ctrl_w, value, line, column, selection, expected) in [
        (
            false,
            "first\nkeep cafe\u{301}  tail",
            1,
            13,
            None,
            "first\nkeep tail",
        ),
        (
            true,
            "prefix foobar tail",
            0,
            9,
            Some((0, 11)),
            "prefix foar tail",
        ),
        (true, "first\nsecond tail", 1, 0, None, "firstsecond tail"),
    ] {
        app.editor = text_editor::Content::with_text(value);
        app.editor.move_to(text_editor::Cursor {
            position: text_editor::Position { line, column },
            selection: selection.map(|(line, column)| text_editor::Position { line, column }),
        });
        delete_word_in_composer(&mut app, ctrl_w);
        assert_eq!(app.editor.text(), expected);
        dispatch(&mut app, Message::SaveDraft).await;
        let saved = app
            .harness
            .as_ref()
            .unwrap()
            .store
            .load_session(app.selected.as_ref().unwrap())
            .unwrap();
        assert_eq!(saved.draft.text, expected);
    }
}

fn delete_word_in_composer(app: &mut App, ctrl_w: bool) {
    let mut renderer = header_renderer();
    let messages = {
        let view = pointer_input(
            app.composer_editor("fixture", false),
            false,
            Default::default(),
        );
        let mut ui = iced_runtime::UserInterface::build(
            view,
            iced::Size::new(400., 100.),
            iced_runtime::user_interface::Cache::new(),
            &mut renderer,
        );
        ui.update(
            &[iced::Event::Mouse(mouse::Event::ButtonPressed(
                mouse::Button::Left,
            ))],
            mouse::Cursor::Available(iced::Point::new(10., 10.)),
            &mut renderer,
            &mut iced::advanced::clipboard::Null,
            &mut Vec::new(),
        );
        word_delete_messages(&mut ui, &mut renderer, ctrl_w)
    };
    for message in messages {
        let _ = app.update(message);
    }
}

#[tokio::test]
async fn sidebar_search_shares_the_window_with_composer_completions() {
    let mut app = app();
    let root = app.smoke_dir.clone().unwrap();
    stored_session(&mut app, root).await;
    type_message(&mut app, "/com").await;
    let size = Size::new(app.window_width, app.window_height);
    let mut renderer = header_renderer();
    let mut cache = Default::default();
    let escape = footer_key(keyboard::key::Named::Escape);

    app.modal = Some(Modal::AddProject);
    dispatch(&mut app, escape.clone()).await;
    assert!(app.modal.is_none());
    assert!(app.file_completion.is_open());

    drive_ui_messages(
        App::view,
        &mut app,
        &mut renderer,
        &mut cache,
        size,
        vec![Message::ToggleSearch, escape.clone()],
    )
    .await;
    assert!(!app.search_active);
    assert!(app.file_completion.is_open());

    drive_ui_messages(
        App::view,
        &mut app,
        &mut renderer,
        &mut cache,
        size,
        vec![Message::ToggleSearch],
    )
    .await;
    let clicks = {
        let mut ui = iced_runtime::UserInterface::build(app.view(), size, cache, &mut renderer);
        let mut bounds = UiBounds::default();
        ui.operate(&renderer, &mut bounds);
        assert_eq!(bounds.focused, Some("session-search".into()));
        let messages = click_at(&mut ui, &mut renderer, bounds.label("/compact").center());
        cache = ui.into_cache();
        messages
    };
    drive_ui_messages(App::view, &mut app, &mut renderer, &mut cache, size, clicks).await;
    assert_eq!(app.editor.text(), "/compact");
    assert!(app.search_active);

    dispatch(&mut app, Message::ComposerHistory(Direction::Undo)).await;
    assert_eq!(app.editor.text(), "/com");
    assert!(app.file_completion.is_open());
    drive_ui_messages(
        App::view,
        &mut app,
        &mut renderer,
        &mut cache,
        size,
        vec![escape],
    )
    .await;
    assert!(app.search_active);
    assert!(!app.file_completion.is_open());
}

#[tokio::test]
async fn spelling_menu_corrects_only_the_clicked_occurrence_as_one_edit() {
    use iced_runtime::{UserInterface, user_interface::Cache};
    let mut app = app();
    let root = app.smoke_dir.clone().unwrap();
    app.spellcheck = spellcheck::tests::pair(&root, "fixture", "2\nreceive\nrésumé\n");
    stored_session(&mut app, root).await;
    app.catalog.settings.spellcheck.enabled = true;
    app.catalog.settings.spellcheck.language = "fixture".into();
    let original = "recieve résumé\r\nrecieve!";
    type_message(&mut app, original).await;
    redraw_editors(&mut app, Some(spellcheck::Field::Draft)).await;
    let pos = |column| text_editor::Position { line: 0, column };
    let selection = text_editor::Cursor {
        position: pos(0),
        selection: Some(pos("recieve résumé".len())),
    };
    app.editor.move_to(selection);
    let mark = app
        .spellcheck
        .draft
        .marks
        .iter()
        .find(|m| m.line == 1)
        .expect("second misspelled occurrence")
        .clone();
    let target = spellcheck::Target {
        revision: app.spellcheck.draft.revision(),
        mark,
    };
    dispatch(
        &mut app,
        Message::SpellingMenu(target, iced::Point::new(120., 120.)),
    )
    .await;
    assert_eq!(app.editor.cursor(), selection);

    let size = iced::Size::new(app.window_width, app.window_height);
    let mut renderer = header_renderer();
    let mut ui = UserInterface::build(app.view(), size, Cache::new(), &mut renderer);
    let mut bounds = UiBounds::default();
    ui.operate(&renderer, &mut bounds);
    let choice = bounds.label("receive");
    assert!(iced::Rectangle::with_size(size).contains(choice.center()));
    let choices = click_at(&mut ui, &mut renderer, choice.center());
    drop(ui);
    let [accept @ Message::CorrectSpelling(..)] = &choices[..] else {
        panic!("expected a correction, got {choices:?}")
    };
    dispatch(&mut app, accept.clone()).await;
    assert_eq!(app.editor.text(), "recieve résumé\r\nreceive!");
    dispatch(&mut app, Message::ComposerHistory(Direction::Undo)).await;
    assert_eq!(app.editor.text(), original);
    assert_eq!(app.editor.cursor(), selection);
    dispatch(&mut app, Message::ComposerHistory(Direction::Redo)).await;
    assert_eq!(app.editor.text(), "recieve résumé\r\nreceive!");
}

#[tokio::test]
async fn editor_menu_cut_undo_and_switching_target() {
    use text_menu::Action;
    let mut app = app();
    let root = app.smoke_dir.clone().unwrap();
    stored_session(&mut app, root.clone()).await;
    type_message(&mut app, "café λ").await;
    dispatch(
        &mut app,
        Message::Editor(text_editor::Action::Move(
            text_editor::Motion::DocumentStart,
        )),
    )
    .await;
    dispatch(
        &mut app,
        Message::Editor(text_editor::Action::Select(text_editor::Motion::WordRight)),
    )
    .await;
    let open = {
        let mut renderer = header_renderer();
        let editor = app.composer_editor("fixture", false);
        let mut ui = iced_runtime::UserInterface::build(
            pointer_input(editor, false, Default::default()),
            Size::new(400., 100.),
            Default::default(),
            &mut renderer,
        );
        ui.operate(
            &renderer,
            &mut iced::advanced::widget::operation::focusable::focus("composer".into()),
        );
        right_click(&mut ui, &mut renderer, iced::Point::new(21., 21.))
    };
    dispatch(&mut app, open.clone()).await;
    assert_eq!(
        copied_text(app.update(Message::TextAction(Action::Cut))).await,
        "café"
    );
    assert_eq!(app.editor.text(), " λ");
    dispatch(&mut app, open.clone()).await;
    dispatch(
        &mut app,
        Message::TextAction(Action::History(Direction::Undo)),
    )
    .await;
    assert_eq!(app.editor.selection().as_deref(), Some("café"));
    let _ = app.update(Message::Paste);
    dispatch(&mut app, open.clone()).await;
    dispatch(&mut app, Message::TextAction(Action::Cut)).await;
    dispatch(
        &mut app,
        Message::AttachmentLoaded(Ok(crate::attachments::Input::Text("tea".into()))),
    )
    .await;
    assert_eq!(app.editor.text(), "tea λ");
    dispatch(&mut app, open).await;
    stored_session(&mut app, root).await;
    type_message(&mut app, "next").await;
    dispatch(&mut app, Message::Editor(text_editor::Action::SelectAll)).await;
    dispatch(&mut app, Message::TextAction(Action::Cut)).await;
    assert_eq!(app.editor.text(), "next");
}

#[tokio::test]
async fn input_menu_targets_graphemes_and_preserves_a_modal_on_dismissal() {
    use text_menu::{Action, Input};
    let mut app = app();
    app.modal = Some(Modal::Rename("editing".into()));
    app.modal_input = "aλe\u{301}z".into();
    let mut renderer = header_renderer();
    let open = {
        use iced::advanced::widget::operation::{focusable, text_input as input};
        let field = Input::Modal
            .view("", &app.modal_input)
            .id("fixture")
            .font(iced::Font::MONOSPACE)
            .size(16)
            .padding(0);
        let mut ui = iced_runtime::UserInterface::build(
            pointer_input(field.into(), false, Default::default()),
            Size::new(240., 40.),
            Default::default(),
            &mut renderer,
        );
        ui.operate(&renderer, &mut focusable::focus("fixture".into()));
        ui.operate(&renderer, &mut input::select_range("fixture".into(), 3, 1));
        right_click(&mut ui, &mut renderer, iced::Point::new(20., 10.))
    };
    dispatch(&mut app, open.clone()).await;
    let size = Size::new(app.window_width, app.window_height);
    let mut ui =
        iced_runtime::UserInterface::build(app.view(), size, Default::default(), &mut renderer);
    let messages = click_at(
        &mut ui,
        &mut renderer,
        iced::Point::new(size.width - 8., size.height - 8.),
    );
    drop(ui);
    for message in messages {
        dispatch(&mut app, message).await;
    }
    assert!(app.modal.is_some() && app.context_menu.is_none());
    dispatch(&mut app, open).await;
    assert_eq!(
        copied_text(app.update(Message::TextAction(Action::Cut))).await,
        "λe\u{301}"
    );
    assert_eq!(app.modal_input, "az");
    let reopen = || Message::TextMenu(Input::Modal.target(1, 1), iced::Point::ORIGIN);
    dispatch(&mut app, reopen()).await;
    for stale in [true, false] {
        let pasted = menu_paste(&mut app, "é\n!").await;
        if stale {
            dispatch(&mut app, Message::CloseMenu).await;
            dispatch(&mut app, reopen()).await;
        }
        dispatch(&mut app, pasted).await;
        if stale {
            assert_eq!(app.modal_input, "az");
        }
    }
    assert_eq!(app.modal_input, "aé!z");
}

#[tokio::test]
async fn delayed_pastes_keep_edits_and_undo_in_the_original_session() {
    let mut app = app();
    let root = app.smoke_dir.clone().unwrap();
    stored_session(&mut app, root).await;
    let id = app.current().unwrap().id.clone();
    type_message(&mut app, "tail").await;
    dispatch(
        &mut app,
        Message::Editor(text_editor::Action::Move(
            text_editor::Motion::DocumentStart,
        )),
    )
    .await;
    let _ = app.update(Message::Paste);
    type_message(&mut app, " after ").await;
    let _ = app.update(Message::Paste);
    type_message(&mut app, "λ ").await;
    dispatch(&mut app, Message::New).await;
    let _ = app.update(Message::AttachmentLoaded(Ok(
        crate::attachments::Input::Text("first".into()),
    )));
    dispatch(
        &mut app,
        Message::AttachmentLoaded(Err("clipboard disconnected".into())),
    )
    .await;
    assert!(app.error.is_some());
    assert!(app.current().is_none());
    assert_eq!(
        app.harness
            .as_ref()
            .unwrap()
            .store
            .load_session(&id)
            .unwrap()
            .draft
            .text,
        "first after λ tail"
    );
    dispatch(&mut app, Message::Select(id)).await;
    dispatch(&mut app, Message::ComposerHistory(Direction::Undo)).await;
    assert_eq!(app.composer_message().text, "first after tail");
}

#[tokio::test]
async fn long_paste_expands_once_only_on_an_immediate_repeat() {
    use crate::{attachments::Input, pastes::LINE_LIMIT};
    use text_editor::{Action, Edit, Motion};

    let mut app = app();
    let root = app.smoke_dir.clone().unwrap();
    dispatch(&mut app, Message::Create(root)).await;
    let short = "λ\r\n".repeat(LINE_LIMIT);
    let long = format!("{short}last line");
    app.apply_composer_input(Input::Text(short.clone()));
    assert_eq!(app.editor.text(), short);
    dispatch(&mut app, Message::Editor(Action::SelectAll)).await;
    let loaded = || Message::AttachmentLoaded(Ok(Input::Text(long.clone())));
    let _ = app.update(Message::Paste);
    let _ = app.update(Message::Paste);
    let _ = app.update(loaded());
    assert_eq!(app.editor.line_count(), 1);
    dispatch(&mut app, loaded()).await;
    assert_eq!(app.editor.text(), long);
    dispatch(&mut app, Message::ComposerHistory(Direction::Undo)).await;
    assert_eq!(app.editor.line_count(), 1);
    dispatch(&mut app, Message::Editor(Action::Edit(Edit::Backspace))).await;
    assert!(app.new_draft.message.is_empty());
    dispatch(&mut app, Message::ComposerHistory(Direction::Undo)).await;
    assert_eq!(app.new_draft.message, long);

    dispatch(&mut app, Message::Editor(Action::SelectAll)).await;
    let _ = app.update(Message::Paste);
    dispatch(
        &mut app,
        Message::Editor(Action::Move(Motion::DocumentStart)),
    )
    .await;
    let _ = app.update(Message::Paste);
    let _ = app.update(loaded());
    dispatch(&mut app, loaded()).await;
    assert_eq!(app.editor.line_count(), 1);
    assert_eq!(app.composer_message().text, long.repeat(2));
}

#[tokio::test]
async fn long_paste_click_expands_the_wrapped_tag_in_place() {
    use crate::{attachments::Input, growing_editor::PADDING, pastes::LINE_LIMIT};
    use iced::advanced::text::{Editor as _, editor::Selection};
    use text_editor::{Action, Motion};

    let mut app = app();
    let root = app.smoke_dir.clone().unwrap();
    stored_session(&mut app, root).await;
    let prefix = "Can you help me debug this failure? ";
    type_message(&mut app, prefix).await;
    let log = format!("{}failure λ\n", "ok\n".repeat(LINE_LIMIT));
    app.apply_composer_input(Input::Text(log.clone()));
    dispatch(
        &mut app,
        Message::Editor(Action::Move(Motion::DocumentStart)),
    )
    .await;
    type_message(&mut app, "界\n").await;
    dispatch(&mut app, Message::Editor(Action::Move(Motion::DocumentEnd))).await;
    dispatch(&mut app, Message::Editor(Action::Select(Motion::Left))).await;
    assert_eq!(app.editor.selection().as_deref(), Some(log.as_str()));
    let mut renderer = header_renderer();
    let mut ui = iced_runtime::UserInterface::build(
        app.composer_editor("test", false),
        Size::new(360., 300.),
        Default::default(),
        &mut renderer,
    );
    let point = app.editor.with_editor(|editor| {
        let Selection::Range(rects) = editor.selection() else {
            panic!("tag not selected")
        };
        let tag = rects
            .iter()
            .max_by(|a, b| a.width.total_cmp(&b.width))
            .unwrap();
        assert!(tag.width > app.catalog.settings.font_size * 5.);
        tag.center() + iced::Vector::new(PADDING, PADDING)
    });
    let mut scroll = Vec::new();
    ui.update(
        &[iced::Event::Mouse(mouse::Event::WheelScrolled {
            delta: mouse::ScrollDelta::Lines { x: 0., y: 1. },
        })],
        mouse::Cursor::Available(point),
        &mut renderer,
        &mut iced::advanced::clipboard::Null,
        &mut scroll,
    );
    assert!(
        scroll
            .iter()
            .any(|message| matches!(message, Message::Editor(Action::Scroll { .. })))
    );
    let messages = click_at(&mut ui, &mut renderer, point);
    drop(ui);
    for message in messages {
        dispatch(&mut app, message).await;
    }
    assert_eq!(app.editor.text(), format!("界\n{prefix}{log}"));
}
