use super::*;

fn empty_git_repo() -> tempfile::TempDir {
    let repo = tempfile::tempdir().unwrap();
    let output = std::process::Command::new("git")
        .args(["init", "--template=", "--initial-branch=main"])
        .current_dir(repo.path())
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    repo
}

#[tokio::test]
async fn git_refreshes_on_selection_idle_ticks_and_refocus() {
    let mut app = app();
    let repo = empty_git_repo();
    let file = repo.path().join("new.txt");
    std::fs::write(&file, "one\ntwo\n").unwrap();

    dispatch(&mut app, Message::Create(repo.path().to_owned())).await;
    assert!(!app.running());
    assert!(matches!(
        app.git_info(),
        Some(crate::git::Info::Changes {
            added: 2,
            removed: 0,
            ..
        })
    ));

    std::fs::write(&file, "one\ntwo\nthree\n").unwrap();
    dispatch(
        &mut app,
        Message::Event(iced::Event::Window(window::Event::Unfocused)),
    )
    .await;

    dispatch(&mut app, Message::GitTick).await;
    assert!(matches!(
        app.git_info(),
        Some(crate::git::Info::Changes {
            added: 3,
            removed: 0,
            ..
        })
    ));

    std::fs::remove_file(file).unwrap();
    dispatch(
        &mut app,
        Message::Event(iced::Event::Window(window::Event::Focused)),
    )
    .await;
    assert!(matches!(
        app.git_info(),
        Some(crate::git::Info::Changes { added: 0, .. })
    ));
}

#[tokio::test]
async fn git_cache_follows_projects_and_retains_background_results() {
    let mut app = app();
    let a = PathBuf::from("/project-a");
    let b = PathBuf::from("/project-b");
    let changes = |added| {
        Some(crate::git::Info::Changes {
            unreadable: 0,
            branch: "main".into(),
            added,
            removed: 0,
        })
    };
    let assert_added = |app: &App, expected: u64| {
        assert!(
            matches!(
                app.git_info(),
                Some(crate::git::Info::Changes {
                    branch,
                    added,
                    removed: 0,
                    ..
                }) if branch == "main" && *added == expected
            ),
            "expected main +{expected}, got {:?}",
            app.git_info()
        );
    };

    let _ = app.update(Message::Selected(Ok((
        Selection::Draft(a.clone(), None),
        None,
    ))));
    assert!(app.git_info().is_none());
    let _ = app.update(Message::Git(a.clone(), changes(2)));
    assert_added(&app, 2);
    let _ = app.update(Message::GitTick);

    let _ = app.update(Message::Selected(Ok((
        Selection::Draft(b.clone(), None),
        None,
    ))));
    assert!(
        app.git_info().is_none(),
        "never display another project's counts"
    );
    let _ = app.update(Message::Git(b.clone(), changes(7)));
    let _ = app.update(Message::Git(a.clone(), changes(3)));
    assert_added(&app, 7);

    let _ = app.update(Message::Selected(Ok((
        Selection::Draft(a.clone(), None),
        None,
    ))));
    assert_added(&app, 3);
    let _ = app.update(Message::Git(a, None));
    assert!(
        app.git_info().is_none(),
        "a non-repository result clears the cache"
    );
    let _ = app.update(Message::Selected(Ok((Selection::Draft(b, None), None))));
    assert_added(&app, 7);
}

#[tokio::test]
async fn footer_hides_whole_items_in_priority_order_without_wrapping() {
    let mut app = app();
    let path = PathBuf::from("/footer-project");
    dispatch(&mut app, Message::Create(path.clone())).await;
    app.git.insert(
        path,
        crate::git::Info::Changes {
            unreadable: 0,
            branch: "main".into(),
            added: 17,
            removed: 23,
        },
    );
    let mut session = app.current().unwrap().clone();
    session.usage.input = 731;
    let mut states = Vec::new();
    let mut previous_count = 0;
    for width in (20..=700).step_by(30) {
        let width = width as f32;
        let bounds = ui_bounds(
            app.footer_content(&session, width),
            iced::Size::new(width, 100.),
        );
        let contains = |value: &str| bounds.labels.iter().any(|(label, _)| label == value);
        let git = contains("main");
        let project = contains("footer-project");
        for count in ["17", "23"] {
            assert_eq!(
                bounds
                    .labels
                    .iter()
                    .any(|(label, _)| label.ends_with(count)),
                git
            );
        }
        let context = bounds.labels.iter().any(|(label, _)| label.contains("731"));
        assert_eq!(context, !bounds.labels.is_empty());
        assert!(bounds.labels.len() >= previous_count);
        previous_count = bounds.labels.len();
        states.push((context, git, project));
        if let Some((_, first)) = bounds.labels.first() {
            let baseline = first.center_y();
            assert!(
                bounds.labels.iter().all(|(_, b)| {
                    (b.center_y() - baseline).abs() < 2. && b.x + b.width <= width + 1.
                }),
                "footer items wrapped or overflowed at width {width}: {:?}",
                bounds.labels
            );
        }
    }
    states.dedup();
    assert_eq!(
        states,
        [
            (false, false, false),
            (true, false, false),
            (true, true, false),
            (true, true, true)
        ]
    );
}

#[tokio::test]
async fn persistent_picker_reserves_the_full_shaped_label_width() {
    let app = app();
    let mut session = Session::new("/picker".into(), &app.catalog.settings);
    session.select_model(radar_core::models::ASTRA.id, &app.catalog.settings);
    session.effort = PERSISTENT.into();
    let size = Size::new(600., 60.);
    for fast in [false, true] {
        session.fast = fast;
        let picker = ui_bounds(app.model_selector(&session, false), size);
        let (label, allocated) = &picker.labels[0];
        let natural = ui_bounds(
            crate::ellipsized_text::shrinking_ellipsized_text(label, 12., None),
            size,
        );
        assert!(
            allocated.width >= natural.labels[0].1.width,
            "{label} was clipped (fast={fast})"
        );
    }
}

#[tokio::test]
async fn footer_selector_outside_click_focuses_editor_and_activates_buttons() {
    use iced_runtime::{UserInterface, user_interface::Cache};

    let mut app = app();
    dispatch(&mut app, Message::Create(PathBuf::from("/footer-project"))).await;
    dispatch(&mut app, Message::ToggleFooterMenu).await;
    let mut renderer = header_renderer();
    let size = iced::Size::new(app.window_width, app.window_height);
    let mut ui = UserInterface::build(app.view(), size, Cache::new(), &mut renderer);
    let mut bounds = UiBounds::default();
    ui.operate(&renderer, &mut bounds);
    let editor = bounds.composer.expect("composer bounds");
    let point = iced::Point::new(
        editor.x + editor.width - crate::growing_editor::PADDING,
        editor.center_y(),
    );
    let messages = click_at(&mut ui, &mut renderer, point);
    let cache = ui.into_cache();
    for message in messages {
        dispatch(&mut app, message).await;
    }
    assert!(!app.footer_menu_open);

    let mut ui = UserInterface::build(app.view(), size, cache, &mut renderer);
    let mut messages = Vec::new();
    ui.update(
        &[iced::Event::Keyboard(keyboard::Event::KeyPressed {
            key: keyboard::Key::Character("x".into()),
            modified_key: keyboard::Key::Character("x".into()),
            physical_key: keyboard::key::Physical::Code(keyboard::key::Code::KeyX),
            location: keyboard::Location::Standard,
            modifiers: keyboard::Modifiers::empty(),
            text: Some("x".into()),
            repeat: false,
        })],
        mouse::Cursor::Unavailable,
        &mut renderer,
        &mut iced::advanced::clipboard::Null,
        &mut messages,
    );
    let cache = ui.into_cache();
    for message in messages {
        dispatch(&mut app, message).await;
    }
    assert_eq!(app.editor.text(), "x");

    dispatch(&mut app, Message::ToggleFooterMenu).await;
    let mut ui = UserInterface::build(app.view(), size, cache, &mut renderer);
    let mut bounds = UiBounds::default();
    ui.operate(&renderer, &mut bounds);
    let session = app.current().unwrap();
    let picker = ui_bounds(app.model_selector(session, false), size);
    let selector = bounds.label(&picker.labels[0].0).center();
    let mut cache = ui.into_cache();
    for event in [
        mouse::Event::ButtonPressed(mouse::Button::Left),
        mouse::Event::ButtonReleased(mouse::Button::Left),
    ] {
        let mut ui = UserInterface::build(app.view(), size, cache, &mut renderer);
        let mut messages = Vec::new();
        ui.update(
            &[iced::Event::Mouse(event)],
            mouse::Cursor::Available(selector),
            &mut renderer,
            &mut iced::advanced::clipboard::Null,
            &mut messages,
        );
        cache = ui.into_cache();
        for message in messages {
            dispatch(&mut app, message).await;
        }
        assert!(!app.footer_menu_open);
    }

    dispatch(&mut app, Message::ToggleSettings).await;
    dispatch(&mut app, Message::ToggleFooterMenu).await;
    let mut ui = UserInterface::build(app.view(), size, cache, &mut renderer);
    let mut bounds = UiBounds::default();
    ui.operate(&renderer, &mut bounds);
    let close = bounds.top_rail_control(size.width);
    let messages = click_at(&mut ui, &mut renderer, close.center());
    drop(ui);
    for message in messages {
        dispatch(&mut app, message).await;
    }
    assert!(!app.footer_menu_open);
    assert!(app.right_panel != Some(RightPanel::Settings));
}

#[tokio::test]
async fn changes_counts_toggle_panel_and_refresh_expanded_file_after_same_size_edit() {
    use super::changes::Action;
    let mut app = app();
    let repo = empty_git_repo();
    let root = repo.path();
    let directory = "src/nested/component/with/a/long/directory/name";
    std::fs::create_dir_all(root.join(directory)).unwrap();
    let path = Path::new(directory).join("new.txt");
    std::fs::write(root.join(&path), "first version\nline 2\n").unwrap();
    dispatch(&mut app, Message::Create(root.to_owned())).await;
    let click_count = |app: &App| {
        let mut renderer = header_renderer();
        let mut ui = iced_runtime::UserInterface::build(
            app.footer_content(app.current().unwrap(), 900.),
            Size::new(900., 100.),
            Default::default(),
            &mut renderer,
        );
        let mut bounds = UiBounds::default();
        ui.operate(&renderer, &mut bounds);
        click_at(&mut ui, &mut renderer, bounds.label("+2").center())
            .pop()
            .unwrap()
    };
    for expected_open in [true, false, true] {
        let click = click_count(&app);
        dispatch(&mut app, click).await;
        assert_eq!(app.right_panel == Some(RightPanel::Changes), expected_open);
    }
    let expand = {
        let size = Size::new(app.panel_width(), 440.);
        let mut renderer = header_renderer();
        let mut ui = iced_runtime::UserInterface::build(
            app.changes_panel(),
            size,
            Default::default(),
            &mut renderer,
        );
        let mut bounds = UiBounds::default();
        ui.operate(&renderer, &mut bounds);
        let name = bounds.label("new.txt");
        click_at(&mut ui, &mut renderer, name.center())
            .pop()
            .unwrap()
    };
    assert!(matches!(&expand, Message::Changes(Action::File(clicked)) if clicked == &path));
    dispatch(&mut app, expand).await;
    let panel = |app: &App| displayed_text(app.changes_panel(), Size::new(480., 800.));
    assert!(panel(&app).contains("first version"));

    std::fs::write(root.join(&path), "other version\nline 2\n").unwrap();
    dispatch(&mut app, Message::GitTick).await;
    assert!(
        panel(&app).contains("other version"),
        "expanded patch must follow edits even with identical counts"
    );

    dispatch(&mut app, Message::Changes(Action::File(path.clone()))).await;
    let expand = app.update(Message::Changes(Action::File(path.clone())));
    let mut stream = iced_runtime::task::into_stream(expand).unwrap();
    let Some(iced_runtime::Action::Output(late @ Message::Changes(Action::Patch(..)))) =
        iced::futures::StreamExt::next(&mut stream).await
    else {
        panic!("patch completion")
    };
    let _ = app.update(Message::CloseRightPanel);
    let _ = app.update(late);
    let outgoing = panel(&app);
    assert!(outgoing.contains("new.txt") && !outgoing.contains("other version"));
    dispatch(&mut app, Message::Changes(Action::Toggle)).await;
    assert!(
        !panel(&app).contains("other version"),
        "reopen starts with collapsed files"
    );
    let queued = app.update(Message::Changes(Action::File(path.clone())));
    let _ = app.update(Message::CloseRightPanel);
    assert!(
        iced::futures::StreamExt::next(&mut iced_runtime::task::into_stream(queued).unwrap())
            .await
            .is_none(),
        "close cancels outstanding patch work without waiting for the animation"
    );
    std::fs::remove_file(root.join(path)).unwrap();
    dispatch(&mut app, Message::Changes(Action::Toggle)).await;
    dispatch(&mut app, Message::GitTick).await;
    assert!(!panel(&app).contains("new.txt"));
    dispatch(&mut app, Message::ToggleSettings).await;
    assert!(app.right_panel == Some(RightPanel::Settings));
}
