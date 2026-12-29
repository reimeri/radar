use super::*;

#[tokio::test]
async fn escape_from_answer_dictation_returns_keyboard_input_to_the_text_answer() {
    let mut app = app();
    let path = app.smoke_dir.clone().unwrap();
    stored_session(&mut app, path).await;
    dispatch(&mut app, Message::Account(Some("fixture".into()))).await;
    app.stage_smoke_questionnaire(
        radar_core::questionnaire::Request::parse(
            r#"{"questions":[{"id":"q","question":"Any notes?","kind":"text"}]}"#,
        )
        .unwrap(),
    );
    let id = app.active_questionnaire.clone().unwrap();
    let _capture = app.update(Message::Dictate(dictation::Target::Answer(id.clone(), 0)));
    let mut renderer = header_renderer();
    let size = Size::new(720., 480.);
    let mut cache =
        iced_runtime::UserInterface::build(app.center(), size, Default::default(), &mut renderer)
            .into_cache();
    drive_ui_messages(
        App::center,
        &mut app,
        &mut renderer,
        &mut cache,
        size,
        vec![escape(false)],
    )
    .await;
    let mut messages = vec![];
    iced_runtime::UserInterface::build(app.center(), size, cache, &mut renderer).update(
        &[iced::Event::InputMethod(
            iced::advanced::input_method::Event::Commit("typed after Esc".into()),
        )],
        mouse::Cursor::Unavailable,
        &mut renderer,
        &mut iced::advanced::clipboard::Null,
        &mut messages,
    );
    for message in messages {
        dispatch(&mut app, message).await;
    }
    assert_eq!(app.questionnaires[&id].editor().text(), "typed after Esc");
}

#[tokio::test]
async fn questionnaires_preserve_session_drafts_queue_and_modal_priority() {
    let mut app = app();
    let path = app.smoke_dir.clone().unwrap();
    stored_session(&mut app, path.clone()).await;
    type_message(&mut app, "Unsent composer draft").await;
    let owner = app.selected.clone().unwrap();
    let h = app.harness.as_ref().unwrap().clone();
    h.edit(&owner, |s| {
        for id in ["first-ask", "second-ask"] {
            smoke::post_fixture_question(
                s,
                id,
                r#"{"questions":[{"id":"q","question":"Required answer?","kind":"text"}]}"#,
            );
        }
    })
    .unwrap();
    dispatch(&mut app, Message::Changed).await;
    assert_eq!(app.active_questionnaire.as_deref(), Some("first-ask"));
    assert_eq!(sidebar_status(&app, &owner), SessionStatus::Question);
    let q = |id: &str, action| {
        Message::Questionnaire(
            id.into(),
            questionnaire::Message {
                question: 0,
                action,
            },
        )
    };
    dispatch(
        &mut app,
        q(
            "first-ask",
            questionnaire::Action::Editor(text_editor::Action::Edit(text_editor::Edit::Paste(
                Arc::new("Answer draft λ".into()),
            ))),
        ),
    )
    .await;
    dispatch(&mut app, q("first-ask", questionnaire::Action::Toggle)).await;
    stored_session(&mut app, path).await;
    assert!(app.active_questionnaire.is_none());
    type_message(&mut app, "Another session's draft").await;
    dispatch(&mut app, Message::Select(owner.clone())).await;
    assert_eq!(app.editor.text(), "Unsent composer draft");
    assert!(app.questionnaires["first-ask"].collapsed);
    dispatch(&mut app, q("first-ask", questionnaire::Action::Toggle)).await;
    type_message(&mut app, "Should not be pasted").await;
    send_current(&mut app).await;
    assert_eq!(app.editor.text(), "Unsent composer draft");
    app.modal = Some(Modal::Rename(owner.clone()));
    dispatch(&mut app, q("first-ask", questionnaire::Action::Next)).await;
    assert_eq!(
        h.store.load_session(&owner).unwrap().async_questions.len(),
        2
    );
    dispatch(&mut app, escape(false)).await;
    assert!(app.modal.is_none());
    assert_eq!(
        h.store.load_session(&owner).unwrap().async_questions.len(),
        2
    );
    let mut renderer = header_renderer();
    let size = Size::new(830., 600.);
    let mut cache =
        iced_runtime::UserInterface::build(app.center(), size, Default::default(), &mut renderer)
            .into_cache();
    drive_ui_messages(
        App::center,
        &mut app,
        &mut renderer,
        &mut cache,
        size,
        vec![Message::Find(find::Action::Open)],
    )
    .await;
    let messages = {
        let mut ui = iced_runtime::UserInterface::build(app.center(), size, cache, &mut renderer);
        let mut bounds = UiBounds::default();
        ui.operate(&renderer, &mut bounds);
        assert!(app.find.is_some());
        assert!(bounds.focused.is_some());
        let Message::Event(enter) = footer_key(keyboard::key::Named::Enter) else {
            unreachable!()
        };
        let mut messages = Vec::new();
        ui.update(
            &[enter],
            mouse::Cursor::Unavailable,
            &mut renderer,
            &mut iced::advanced::clipboard::Null,
            &mut messages,
        );
        assert!(
            !messages
                .iter()
                .any(|m| matches!(m, Message::Questionnaire(..))),
            "Find's Enter must not submit an answer"
        );
        click_at(&mut ui, &mut renderer, bounds.label("Submit").center())
    };
    for message in messages {
        dispatch(&mut app, message).await
    }
    assert!(
        app.find.is_some(),
        "answering doesn't dismiss the floating popup"
    );
    assert_eq!(app.active_questionnaire.as_deref(), Some("second-ask"));
    assert!(
        h.store
            .load_session(&owner)
            .unwrap()
            .entries
            .iter()
            .any(|e| matches!(e.kind, EntryKind::User { .. })
                && e.text == "Required answer?\nAnswer draft λ")
    );
    dispatch(&mut app, escape(false)).await;
    assert!(app.find.is_none());
    dispatch(&mut app, escape(true)).await;
    assert_eq!(app.active_questionnaire.as_deref(), Some("second-ask"));
    dispatch(&mut app, escape(false)).await;
    assert!(app.active_questionnaire.is_none());
    assert!(app.questionnaires.is_empty());
    assert_eq!(app.editor.text(), "Unsent composer draft");
}

#[tokio::test]
async fn sidebar_search_leaves_questionnaire_interactive() {
    let mut app = app();
    stored_session(&mut app, PathBuf::from("/project")).await;
    dispatch(&mut app, Message::ToggleSearch).await;
    app.stage_smoke_questionnaire(
        radar_core::questionnaire::Request::parse(
            r#"{"questions":[{"id":"target","question":"Which target?","kind":"select","options":["Desktop","Mobile"]},{"id":"notes","question":"Any constraints?","kind":"text"}]}"#,
        )
        .unwrap(),
    );

    let mut renderer = header_renderer();
    let size = Size::new(830., 600.);
    let (cache, selection) = {
        let mut ui = iced_runtime::UserInterface::build(
            app.center(),
            size,
            Default::default(),
            &mut renderer,
        );
        let mut bounds = UiBounds::default();
        ui.operate(&renderer, &mut bounds);
        let selection = click_at(&mut ui, &mut renderer, bounds.label("Mobile").center());
        (ui.into_cache(), selection)
    };
    for message in selection {
        dispatch(&mut app, message).await;
    }

    let mut messages = Vec::new();
    {
        let mut ui = iced_runtime::UserInterface::build(app.center(), size, cache, &mut renderer);
        let Message::Event(enter) = footer_key(keyboard::key::Named::Enter) else {
            unreachable!()
        };
        ui.update(
            &[enter],
            mouse::Cursor::Unavailable,
            &mut renderer,
            &mut iced::advanced::clipboard::Null,
            &mut messages,
        );
    }
    for message in messages {
        dispatch(&mut app, message).await;
    }
    assert!(app.search_active);
    assert!(chat_text(&app).contains("Any constraints?"));
}
#[tokio::test]
async fn questionnaire_draft_survives_eviction_and_dismiss_does_not_send() {
    let mut app = app();
    let project = app.smoke_dir.clone().unwrap();
    stored_session(&mut app, project).await;
    type_message(&mut app, "Unsent composer text").await;
    let owner = app.selected.clone().unwrap();
    let h = app.harness.clone().unwrap();
    let args = r#"{"questions":[{"id":"notes","question":"Any notes?","kind":"text"}]}"#;
    h.edit(&owner, |s| {
        for id in ["notes-first", "notes-second"] {
            smoke::post_fixture_question(s, id, args);
        }
    })
    .unwrap();
    dispatch(&mut app, Message::Changed).await;
    let id = app.active_questionnaire.clone().unwrap();
    let action = |action| {
        Message::Questionnaire(
            id.clone(),
            questionnaire::Message {
                question: 0,
                action,
            },
        )
    };
    let detail = "Keep the answer text aligned when a long line wraps in a narrow conversation.";
    dispatch(
        &mut app,
        action(questionnaire::Action::Editor(text_editor::Action::Edit(
            text_editor::Edit::Paste(Arc::new(format!("Draft answer\n{detail}"))),
        ))),
    )
    .await;
    dispatch(&mut app, action(questionnaire::Action::Toggle)).await;
    stored_session(&mut app, PathBuf::from("/elsewhere")).await;
    assert!(
        h.get(&owner).is_none(),
        "keeping a UI draft must not pin the runtime"
    );
    dispatch(&mut app, Message::Select(owner.clone())).await;
    assert_eq!(app.active_questionnaire.as_ref(), Some(&id));
    assert!(app.questionnaires[&id].collapsed);
    dispatch(&mut app, action(questionnaire::Action::Toggle)).await;
    dispatch(&mut app, action(questionnaire::Action::Next)).await;
    let second = app
        .active_questionnaire
        .clone()
        .expect("second async request");
    assert_ne!(second, id);
    dispatch(&mut app, action(questionnaire::Action::Dismiss)).await;
    assert_eq!(app.active_questionnaire.as_ref(), Some(&second));
    dispatch(
        &mut app,
        Message::Questionnaire(
            second,
            questionnaire::Message {
                question: 0,
                action: questionnaire::Action::Toggle,
            },
        ),
    )
    .await;
    dispatch(&mut app, escape(false)).await;
    assert!(app.active_questionnaire.is_none());
    assert_eq!(app.editor.text(), "Unsent composer text");
    let saved = h.store.load_session(&owner).unwrap();
    assert!(saved.async_questions.is_empty());
    let replies: Vec<_> = saved
        .entries
        .iter()
        .filter(|e| matches!(e.kind, EntryKind::User { .. }))
        .collect();
    assert_eq!(replies.len(), 1, "dismiss must not send another message");
    let index = saved.entries.index_of(&replies[0].id).unwrap();
    let body = format!("Any notes?\nDraft answer\n{detail}");
    let bounds = ui_bounds(app.entry_view(replies[0], index), Size::new(200., 600.));
    let labels: Vec<_> = bounds
        .labels
        .iter()
        .map(|(text, _)| text.as_str())
        .collect();
    assert_eq!(labels, ["Any notes?", "Draft answer", detail]);
    let question = bounds.label("Any notes?");
    let answer = bounds.label("Draft answer");
    let continuation = bounds.label(detail);
    assert!(question.y + question.height <= answer.y);
    assert!(answer.y + answer.height <= continuation.y);
    assert!(continuation.height > answer.height, "long text should wrap");
    dispatch(&mut app, Message::Find(find::Action::Open)).await;
    for (query, expected) in [(&*id, None), ("Draft answer", body.find("Draft answer"))] {
        dispatch(&mut app, Message::Find(find::Action::Query(query.into()))).await;
        let paint = app
            .find
            .as_ref()
            .unwrap()
            .paint(index, &app.current().unwrap().entries[index]);
        assert_eq!(paint.active.map(|hit| hit.start), expected);
    }
    {
        let mut selection = app.chat_selection.borrow_mut();
        let at = |byte| Position {
            entry: index,
            block: 0,
            byte,
        };
        selection.anchor = Some(at(0));
        selection.focus = Some(at(body.len()));
    }
    assert_eq!(
        copied_text(app.update_inner(Message::CopySelection)).await,
        body
    );
}

#[tokio::test]
async fn questionnaire_drops_follow_the_answer_and_never_replace_required_text() {
    use questionnaire::Action;
    let mut app = app();
    let root = app.smoke_dir.clone().unwrap();
    stored_session(&mut app, root.clone()).await;
    let id = app.selected.clone().unwrap();
    let h = app.harness.as_ref().unwrap().clone();
    h.edit(&id, |s| smoke::post_fixture_question(s, "ask", r#"{"questions":[{"id":"before","question":"Before?","kind":"select","options":["Desktop"]},{"id":"after","question":"After?","kind":"text"}]}"#)).unwrap();
    dispatch(&mut app, Message::Changed).await;
    let action = |question, action| {
        Message::Questionnaire("ask".into(), questionnaire::Message { question, action })
    };
    let file = |name, bytes: &[u8]| {
        let path = root.join(name);
        std::fs::write(&path, bytes).unwrap();
        Message::Event(iced::Event::Window(window::Event::FileDropped(path)))
    };
    let png = || file("before.png", include_bytes!("../../fixtures/media.png"));
    let gif = || file("after.gif", include_bytes!("../../fixtures/media.gif"));
    dispatch(&mut app, png()).await;
    dispatch(&mut app, action(0, Action::Next)).await;
    assert_eq!(
        app.questionnaires["ask"].attachments()[0]
            .image()
            .unwrap()
            .mime,
        "image/png"
    );
    assert_eq!(app.questionnaires["ask"].current, 0);

    let pdf = root.join("brief.pdf");
    std::fs::write(&pdf, b"example document").unwrap();
    let _ = app.update(action(0, Action::Paste { editor: true }));
    let batch = app.update(Message::AttachmentPaths(vec![root.join("before.png"), pdf]));
    dispatch(&mut app, action(0, Action::Select(0))).await;
    dispatch(&mut app, action(0, Action::Next)).await;
    assert!(app.questionnaires["ask"].attachments().is_empty());
    dispatch(
        &mut app,
        action(
            1,
            Action::Editor(text_editor::Action::Edit(text_editor::Edit::Paste(
                Arc::new("Changed layout".into()),
            ))),
        ),
    )
    .await;
    dispatch(&mut app, action(1, Action::Next)).await;
    assert_eq!(
        app.active_questionnaire.as_deref(),
        Some("ask"),
        "cannot submit while another answer's drop is pending"
    );
    drain(&mut app, batch).await;
    dispatch(&mut app, gif()).await;
    assert_eq!(
        app.questionnaires["ask"].attachments()[0]
            .image()
            .unwrap()
            .mime,
        "image/gif"
    );
    dispatch(&mut app, action(1, Action::Back)).await;
    let attachments = app.questionnaires["ask"].attachments();
    assert_eq!(attachments.len(), 3);
    let remove = Action::RemoveAttachment(0, app.questionnaires["ask"].attachment_epoch());
    dispatch(&mut app, action(0, remove.clone())).await;
    dispatch(&mut app, action(0, remove)).await;
    assert_eq!(app.questionnaires["ask"].attachments().len(), 2);
    dispatch(&mut app, action(0, Action::Next)).await;
    dispatch(&mut app, action(1, Action::Next)).await;

    let mut saved = h.store.load_session(&id).unwrap();
    let entry = saved
        .entries
        .iter()
        .find(|entry| matches!(entry.kind, EntryKind::User { .. }))
        .unwrap();
    let EntryKind::User {
        attachments,
        questionnaire: Some(reply),
        ..
    } = &entry.kind
    else {
        panic!("expected questionnaire reply")
    };
    assert_eq!(
        attachments[reply.pairs[0].attachments.clone()][0]
            .image()
            .unwrap()
            .mime,
        "image/png"
    );
    assert_eq!(
        attachments[reply.pairs[1].attachments.clone()][0]
            .image()
            .unwrap()
            .mime,
        "image/gif"
    );
    assert_eq!(attachments.len(), 3);
    assert!(app.attachments.is_empty());

    let [_, radar_core::chat_attachment::ChatAttachment::File(file)] =
        &attachments[reply.pairs[0].attachments.clone()]
    else {
        panic!("document belongs to first answer")
    };
    let snapshot = file.snapshot.clone();
    saved.consume_pending();
    let snapshot = snapshot.to_str().unwrap();
    let (parts, doc) = saved
        .input
        .iter()
        .filter(|v| v["role"] == "user")
        .find_map(|v| {
            let parts = v["content"].as_array()?;
            let doc = parts.iter().position(|p| {
                p["text"]
                    .as_str()
                    .is_some_and(|s| s.contains("brief.pdf") && s.contains(snapshot))
            })?;
            Some((parts, doc))
        })
        .unwrap();
    assert!(parts[..doc].iter().any(|p| {
        p["text"]
            .as_str()
            .is_some_and(|s| s.contains("Before?") && s.contains("Desktop"))
    }));
    assert_eq!(parts[doc]["type"], "input_text");
    assert!(parts[doc + 1]["text"].as_str().unwrap().contains("After?"));
}

#[tokio::test]
async fn questionnaire_spelling_follows_the_answer_and_preserves_the_composer() {
    use questionnaire::Action;
    let mut app = app();
    let root = app.smoke_dir.clone().unwrap();
    app.spellcheck = spellcheck::tests::pair(&root, "fixture", "2\nreceive\nreply\n");
    stored_session(&mut app, root).await;
    app.catalog.settings.spellcheck.enabled = true;
    app.catalog.settings.spellcheck.language = "fixture".into();
    type_message(&mut app, "reply recieve").await;
    app.stage_smoke_questionnaire(
        radar_core::questionnaire::Request::parse(
            r#"{"questions":[{"id":"a","question":"Which?","kind":"select","options":["reply"]},{"id":"b","question":"Why?","kind":"text"}]}"#,
        ).unwrap(),
    );
    let id = app.active_questionnaire.clone().unwrap();
    let answer = |question, action| {
        Message::Questionnaire(id.clone(), questionnaire::Message { question, action })
    };
    let paste = |text: &str| {
        Action::Editor(text_editor::Action::Edit(text_editor::Edit::Paste(
            Arc::new(text.into()),
        )))
    };
    dispatch(&mut app, answer(0, paste("recieve!"))).await;
    redraw_editors(&mut app, Some(spellcheck::Field::Draft)).await;
    let mark = spellcheck::Mark {
        line: 0,
        bytes: 0..7,
    };
    assert_eq!(app.spellcheck.draft.marks, std::slice::from_ref(&mark));
    let menu = |app: &App| {
        Message::SpellingMenu(
            spellcheck::Target {
                revision: app.spellcheck.draft.revision(),
                mark: mark.clone(),
            },
            iced::Point::ORIGIN,
        )
    };
    let stale = menu(&app);
    dispatch(&mut app, answer(0, Action::Next)).await;
    assert!(app.spellcheck.draft.marks.is_empty());
    dispatch(&mut app, answer(1, paste("recieve reply"))).await;
    redraw_editors(&mut app, Some(spellcheck::Field::Draft)).await;
    assert_eq!(app.spellcheck.draft.marks, std::slice::from_ref(&mark));
    dispatch(&mut app, stale).await;
    assert!(app.context_menu.is_none());

    let open = menu(&app);
    dispatch(&mut app, open).await;
    let Some(ContextMenu::At(MenuTarget::Spelling(target, Some(choices)), _)) = &app.context_menu
    else {
        panic!("missing suggestions");
    };
    let choice = choices.iter().position(|word| word == "receive").unwrap();
    let correct = Message::CorrectSpelling(target.clone(), choice);
    dispatch(&mut app, correct).await;
    assert_eq!(app.questionnaires[&id].editor().text(), "receive reply");
    assert!(app.spellcheck.draft.marks.is_empty());
    dispatch(&mut app, answer(1, Action::History(Direction::Undo))).await;
    assert_eq!(app.questionnaires[&id].editor().text(), "recieve reply");
    dispatch(&mut app, answer(1, Action::Dismiss)).await;
    redraw_editors(&mut app, Some(spellcheck::Field::Draft)).await;
    assert_eq!(app.editor.text(), "reply recieve");
    assert_eq!(
        app.spellcheck.draft.marks,
        [spellcheck::Mark {
            line: 0,
            bytes: 6..13
        }]
    );
}

#[tokio::test]
async fn questionnaire_delayed_text_pastes_keep_edits_in_order_even_on_failure() {
    use crate::attachments::Input;
    use questionnaire::Action;
    let mut app = app();
    let root = app.smoke_dir.clone().unwrap();
    stored_session(&mut app, root).await;
    app.stage_smoke_questionnaire(
        radar_core::questionnaire::Request::parse(
            r#"{"questions":[{"id":"q","question":"Label?","kind":"text"}]}"#,
        )
        .unwrap(),
    );
    let action = |action| {
        Message::Questionnaire(
            "smoke-questionnaire".into(),
            questionnaire::Message {
                question: 0,
                action,
            },
        )
    };
    let type_char = |ch| {
        action(Action::Editor(text_editor::Action::Edit(
            text_editor::Edit::Insert(ch),
        )))
    };
    dispatch(
        &mut app,
        Message::TextMenu(
            text_menu::Target::Editor(spellcheck::Field::Draft),
            iced::Point::ORIGIN,
        ),
    )
    .await;
    let _ = app.update(Message::TextAction(text_menu::Action::Paste));
    dispatch(&mut app, type_char('B')).await;
    let _ = app.update(action(Action::Paste { editor: true }));
    dispatch(&mut app, type_char('C')).await;
    let _ = app.update(Message::AttachmentLoaded(Ok(Input::Text("A".into()))));
    dispatch(
        &mut app,
        Message::AttachmentLoaded(Err("clipboard disconnected".into())),
    )
    .await;
    assert!(
        app.error
            .as_deref()
            .unwrap()
            .contains("clipboard disconnected")
    );
    let draft = app.questionnaires.get_mut("smoke-questionnaire").unwrap();
    let submission = draft.update(questionnaire::Message {
        question: 0,
        action: Action::Next,
    });
    let Some(questionnaire::Resolution::Answer(answers)) = submission.resolution else {
        panic!("expected a valid answer")
    };
    assert_eq!(answers[0].text, "ABC");
}

async fn answered_prompt(
    app: &mut App,
    request: &str,
    answers: Vec<radar_core::questionnaire::Answer>,
) -> (usize, Arc<Entry>) {
    stored_session(app, app.smoke_dir.clone().unwrap()).await;
    let id = app.selected.as_ref().unwrap();
    let h = app.harness.as_ref().unwrap();
    h.edit(id, |s| smoke::post_fixture_question(s, "fixture", request))
        .unwrap();
    h.answer_question(id, "fixture", answers, app.catalog.settings.clone())
        .unwrap();
    let session = h.store.load_session(id).unwrap();
    let index = session
        .entries
        .iter()
        .position(|e| matches!(e.kind, EntryKind::User { .. }))
        .unwrap();
    (index, session.entries.shared(index))
}

#[tokio::test]
async fn questionnaire_large_gallery_bounds_previews_and_reveals_following_text() {
    use radar_core::questionnaire::Answer;
    let mut app = app();
    let root = app.smoke_dir.clone().unwrap();
    let photo = radar_core::media::MediaStore::new(root.join("attachments"))
        .image(include_bytes!("../../fixtures/media.png"))
        .unwrap();
    let count = 120;
    let (index, entry) = answered_prompt(&mut app, r#"{"questions":[{"id":"photos","question":"Examples?","kind":"text"},{"id":"change","question":"Design notes:\nRecommendation?","kind":"text"}]}"#,
        vec![
            Answer {
                text: "Examples attached. ".repeat(20),
                attachments: vec![radar_core::chat_attachment::ChatAttachment::Image(photo); count],
            },
            Answer {
                text: "Change the margins.".into(),
                attachments: vec![],
            },
        ],
    ).await;
    let prompt = crate::message_window::Prompt::new(entry.clone(), 500., 16.);
    let paint = crate::conversation_find::Paint::default();
    let render = |paint, expanded, width| {
        displayed_text(
            prompt.view(
                |_| text("photo tile").into(),
                crate::message_window::PromptView {
                    expanded,
                    entry: index,
                    size: 16.,
                    colors: theme::default_colors(),
                    selection: app.chat_selection.clone(),
                    find: paint,
                },
            ),
            Size::new(width, 500.),
        )
    };
    let folded = render(paint.clone(), false, 120.);
    assert!(!folded.contains("photo tile"));
    assert_eq!(
        prompt.visible_attachments(&paint, false, 120., 16.).count(),
        0
    );
    let first = render(paint.clone(), true, 500.);
    assert!(first.contains("Examples attached.") && !first.contains("Design notes:"));
    let tiles = first.matches("photo tile").count();
    assert!(tiles > 0 && tiles < count / 2);
    assert_eq!(
        tiles,
        prompt.visible_attachments(&paint, true, 500., 16.).count()
    );
    let start = entry.text.find("Recommendation?").unwrap();
    let reveal = crate::conversation_find::Paint {
        active: Some(crate::conversation_find::Hit {
            block: 0,
            start,
            end: start + "Recommendation?".len(),
        }),
        reveal: Some(1),
        ..paint
    };
    let last = render(reveal, true, 500.);
    assert!(last.contains("Recommendation?") && !last.contains("Examples attached."));
}
