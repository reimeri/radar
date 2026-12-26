use super::*;

#[tokio::test]
async fn fork_action_opens_an_unsent_draft_and_links_both_sessions() {
    let mut app = app();
    let root = app.smoke_dir.clone().unwrap();
    stored_session(&mut app, root).await;
    let source = app.selected.clone().unwrap();
    type_message(&mut app, "Explore the parser").await;
    send_current(&mut app).await;
    let entry = app.current().unwrap().entries[0].id.clone();
    type_message(&mut app, "Keep this source draft").await;

    dispatch(&mut app, Message::Fork(source.clone(), entry.clone())).await;
    let fork = app.selected.clone().unwrap();
    assert_ne!(source, fork);
    assert_eq!(app.editor.text(), "Explore the parser");
    assert!(app.current().unwrap().entries.is_empty());
    assert!(!app.running());

    dispatch(
        &mut app,
        Message::ViewOriginal(source.clone(), entry.clone()),
    )
    .await;
    assert_eq!(app.selected.as_ref(), Some(&source));
    assert_eq!(app.editor.text(), "Keep this source draft");

    dispatch(&mut app, Message::ShowForks(Some(entry))).await;
    assert!(matches!(app.right_panel, Some(RightPanel::Forks(_))) && app.modal.is_none());
    assert_eq!(app.fork_family(), Some(source.as_str()));

    dispatch(&mut app, Message::Select(fork.clone())).await;
    assert_eq!(app.selected.as_ref(), Some(&fork));
    assert_eq!(app.editor.text(), "Explore the parser");
    assert!(
        matches!(app.right_panel, Some(RightPanel::Forks(_))),
        "stay open while switching within the family"
    );

    let other = app.smoke_dir.clone().unwrap();
    stored_session(&mut app, other).await;
    assert!(!matches!(app.right_panel, Some(RightPanel::Forks(_))) && app.fork_family().is_none());
}

#[tokio::test]
async fn fork_separator_marks_the_inherited_boundary_with_and_without_new_messages() {
    let mut app = app();
    let root = app.smoke_dir.clone().unwrap();
    stored_session(&mut app, root.clone()).await;
    let parent = app.selected.clone().unwrap();
    let h = app.harness.as_ref().unwrap().clone();
    let mut fork = Session::new(root, &app.catalog.settings);
    fork.entries.push(Entry::new(
        EntryKind::Reply { final_at: None },
        "Inherited reply",
    ));
    fork.origin = Some(radar_core::store::ForkOrigin {
        family: parent.clone(),
        parent: parent.clone(),
        entry: "parent-prompt".into(),
        excerpt: "Choose an approach".into(),
        inherited: 1,
    });
    let id = fork.id.clone();
    h.store.save_session(&fork).unwrap();
    h.insert(fork);
    dispatch(&mut app, Message::Select(id.clone())).await;
    let origin = app.current().unwrap().origin.clone().unwrap();
    let with_parent = chat_text(&app);
    let marker_text = displayed_text(app.fork_separator(&origin), Size::new(600., 100.));
    assert!(!marker_text.is_empty());
    assert!(with_parent.find("Inherited reply").unwrap() < with_parent.find(&marker_text).unwrap());
    h.edit(&id, |s| s.accept("Only on this branch".into()))
        .unwrap();
    dispatch(&mut app, Message::Changed).await;
    let transcript = chat_text(&app);
    let marker = transcript.find(&marker_text).unwrap();
    assert_eq!(transcript.matches(&marker_text).count(), 1);
    assert!(
        transcript.find("Inherited reply").unwrap() < marker
            && marker < transcript.find("Only on this branch").unwrap()
    );
    dispatch(&mut app, Message::ShowForks(None)).await;
    assert!(matches!(app.right_panel, Some(RightPanel::Forks(_))));
    h.remove(&parent).unwrap();
    dispatch(&mut app, Message::Changed).await;
    assert!(!matches!(app.right_panel, Some(RightPanel::Forks(_))));
    assert!(app.fork_family().is_none());
    let without_parent = chat_text(&app);
    let deleted = displayed_text(app.fork_separator(&origin), Size::new(600., 100.));
    assert!(!without_parent.contains(&marker_text));
    assert_eq!(without_parent.matches(&deleted).count(), 1);
    let marker = without_parent.find(&deleted).unwrap();
    assert!(
        without_parent.find("Inherited reply").unwrap() < marker
            && marker < without_parent.find("Only on this branch").unwrap()
    );
    h.remove(&id).unwrap();
    dispatch(&mut app, Message::Changed).await;
    assert!(app.presented_panel().is_none());
}
