use super::*;

#[tokio::test]
async fn project_management_persists_names_stash_and_deletes_without_touching_files() {
    let mut app = app();
    let root = app.smoke_dir.clone().unwrap();
    let link_error = "failed to open link";
    dispatch(&mut app, Message::External(Err(link_error.into()))).await;
    dispatch(&mut app, Message::AddProject).await;
    assert!(app.add_project.validation_error.is_none());
    dispatch(
        &mut app,
        Message::ModalInput(root.join("does-not-exist").display().to_string()),
    )
    .await;
    dispatch(&mut app, Message::Confirm).await;
    assert!(matches!(app.modal, Some(Modal::AddProject)));
    assert!(app.add_project.validation_error.is_some());
    assert_eq!(app.error.as_deref(), Some(link_error));
    assert!(app.catalog.projects.is_empty());
    dispatch(&mut app, Message::ErrorDismiss).await;

    let path = root.join("managed-project");
    std::fs::create_dir(&path).unwrap();
    let file = path.join("keep.txt");
    std::fs::write(&file, "project source").unwrap();
    let checkout = root.join("managed-checkout");
    std::fs::create_dir(&checkout).unwrap();
    dispatch(&mut app, Message::ModalInput(path.display().to_string())).await;
    assert!(app.add_project.validation_error.is_none());
    dispatch(&mut app, Message::Confirm).await;
    app.catalog
        .worktree_origins
        .insert(checkout.clone(), path.clone());
    dispatch(&mut app, Message::Create(checkout.clone())).await;
    type_message(&mut app, "Unsent draft").await;
    dispatch(&mut app, Message::SaveDraft).await;

    stored_session(&mut app, path.clone()).await;
    let first = app.selected.clone().unwrap();
    stored_session(&mut app, checkout.clone()).await;
    let second = app.selected.clone().unwrap();
    stored_session(&mut app, root.join("other-project")).await;
    let other = app.selected.clone().unwrap();
    let h = app.harness.as_ref().unwrap().clone();

    let radar_core::store::PublishedImage {
        image: note_image,
        synced,
        ..
    } = h
        .store
        .paste_note_image(&path, include_bytes!("../../fixtures/media.png"))
        .unwrap();
    synced.unwrap();
    h.store
        .save_project_note(&path, "private reminder")
        .unwrap();
    dispatch(&mut app, Message::RenameProject(path.clone())).await;
    dispatch(&mut app, Message::ModalInput("   ".into())).await;
    dispatch(&mut app, Message::Confirm).await;
    assert!(app.modal.is_some());
    assert!(app.error.is_some());
    dispatch(&mut app, Message::ErrorDismiss).await;
    dispatch(&mut app, Message::ModalInput("  My workspace λ  ".into())).await;
    dispatch(&mut app, Message::Confirm).await;
    assert!(displayed_text(app.sidebar(), iced::Size::new(300., 700.)).contains("My workspace λ"));
    dispatch(&mut app, Message::ToggleSearch).await;
    dispatch(&mut app, Message::Search("WORKSPACE λ".into())).await;
    let matches = |app: &App| {
        app.sidebar_rows
            .iter()
            .filter_map(|row| match row {
                SidebarRow::Session(i, _) => Some(app.sessions[*i].id.clone()),
                _ => None,
            })
            .collect::<HashSet<_>>()
    };
    assert_eq!(
        matches(&app),
        HashSet::from([first.clone(), second.clone()])
    );
    dispatch(&mut app, Message::ToggleSearch).await;
    dispatch(&mut app, Message::Favorite(path.clone())).await;
    dispatch(&mut app, Message::StashProject(path.clone())).await;
    let saved = h.store.load().unwrap().0.projects.remove(0);
    assert_eq!(saved.name(), "My workspace λ");
    assert_eq!(saved.path, path);
    assert!(saved.stashed && saved.favorite);
    assert_eq!(
        app.sessions.len(),
        3,
        "stashing must not hide conversations"
    );
    assert_eq!(app.selected.as_ref(), Some(&other));
    dispatch(&mut app, Message::StashProject(path.clone())).await;
    assert!(!h.store.load().unwrap().0.projects[0].stashed);

    dispatch(&mut app, Message::DeleteProject(path.clone())).await;
    dispatch(&mut app, Message::Dismiss).await;
    assert!(
        h.store.load_session(&first).is_ok(),
        "cancel is non-destructive"
    );

    dispatch(&mut app, Message::DeleteProject(path.clone())).await;
    let delete = app.update(Message::Confirm);
    let resume = !app.catalog.settings.resume_last;
    dispatch(&mut app, Message::Resume(resume)).await;
    drain(&mut app, delete).await;
    let catalog = h.store.load().unwrap().0;
    assert_eq!(catalog.settings.resume_last, resume);
    assert!(app.catalog.projects.is_empty());
    assert!(catalog.projects.is_empty());
    assert!(h.store.load_session(&first).is_err());
    assert!(h.store.load_session(&second).is_err());
    assert!(h.store.load_project_note(&path).unwrap().is_empty());
    assert!(!note_image.thumbnail().exists());
    assert!(h.store.load_session(&other).is_ok());
    assert_eq!(app.selected.as_ref(), Some(&other));
    assert_eq!(std::fs::read_to_string(file).unwrap(), "project source");
    assert!(checkout.is_dir());
    assert!(app.new_draft.project.is_none());
    let draft = h.store.load_new_draft().unwrap();
    assert!(draft.project.is_none());
    assert_eq!(
        draft.message, "Unsent draft",
        "deletion must not discard unsent text"
    );
    assert_eq!(catalog.project_origin(&checkout), path);
    assert!(app.error.is_none());

    dispatch(&mut app, Message::AddProject).await;
    dispatch(&mut app, Message::ModalInput(path.display().to_string())).await;
    dispatch(&mut app, Message::Confirm).await;
    stored_session(&mut app, checkout).await;
    let new_id = app.selected.clone().unwrap();
    dispatch(&mut app, Message::DeleteProject(path)).await;
    dispatch(&mut app, Message::Confirm).await;
    assert!(h.store.load_session(&new_id).is_err());
}

#[tokio::test]
async fn welcome_choices_and_settings_autosave_together() {
    use iced::theme::Base;

    let mut app = app();
    let store = app.harness.as_ref().unwrap().store.clone();
    let model = MODELS
        .iter()
        .find(|m| m.id != app.catalog.settings.model)
        .unwrap();
    let theme = theme::PRESETS
        .iter()
        .find(|p| p.theme.extended_palette().is_dark != app.theme().extended_palette().is_dark)
        .unwrap()
        .theme
        .name();
    let fast = app.catalog.settings.models[model.family].fast;
    dispatch(&mut app, Message::ToggleSettings).await;
    dispatch(&mut app, Message::ModelFast(model.family.into(), !fast)).await;
    let save = app.update(Message::Model(model.id.into()));
    dispatch(&mut app, Message::Theme(theme)).await;
    drain(&mut app, save).await;

    let saved = store.load().unwrap().0.settings;
    assert_eq!(saved.theme, theme);
    assert_eq!(saved.model, model.id);
    assert_eq!(saved.models[model.family].fast, !fast);

    dispatch(&mut app, Message::LoggedIn(Ok("fixture account".into()))).await;
    dispatch(&mut app, Message::Create(PathBuf::from("/observatory"))).await;
    let draft = app.current().unwrap();
    assert_eq!(draft.model, model.id);
    assert_eq!(draft.fast, !fast);
}

#[tokio::test]
async fn welcome_sign_in_remains_clickable_with_side_panels_open() {
    let mut app = app();
    let mut renderer = header_renderer();
    for narrow in [false, true] {
        if narrow {
            app.window_width = 860.;
            app.catalog.settings.sidebar_width = 340.;
            app.catalog.settings.settings_width = 425.;
            app.right_panel = Some(RightPanel::Settings);
        }
        let width = app.center_dimensions().1;
        let mut ui = iced_runtime::UserInterface::build(
            app.new_session(),
            Size::new(width, 540.),
            Default::default(),
            &mut renderer,
        );
        assert!((0..540).step_by(10).any(|y| {
            let point = iced::Point::new(width / 2., y as f32);
            matches!(
                click_at(&mut ui, &mut renderer, point).as_slice(),
                [Message::Login]
            )
        }));
    }
}

#[tokio::test]
async fn new_session_shows_projects_only_while_connected() {
    let mut app = app();
    let project = "observatory";
    app.catalog.projects.push(Project {
        path: PathBuf::from(project),
        display_name: None,
        favorite: false,
        stashed: false,
    });
    let visible =
        |app: &App| displayed_text(app.new_session(), Size::new(570., 520.)).contains(project);
    assert!(!visible(&app));
    dispatch(&mut app, Message::LoggedIn(Ok("fixture account".into()))).await;
    assert!(visible(&app));
    dispatch(&mut app, Message::Account(None)).await;
    assert!(!visible(&app));
}

#[tokio::test]
async fn narrow_picker_keeps_add_and_project_names_clickable() {
    let mut app = app();
    app.account = Some("fixture account".into());
    let mut renderer = header_renderer();
    let size = Size::new(150., 540.);
    let path = PathBuf::from("/work/atlas");
    for populated in [false, true] {
        if populated {
            app.catalog.projects.push(Project {
                path: path.clone(),
                display_name: None,
                favorite: false,
                stashed: false,
            });
        }
        let mut ui = iced_runtime::UserInterface::build(
            pointer_input(app.new_session(), false, app.chat_selection.clone()),
            size,
            Default::default(),
            &mut renderer,
        );
        let mut bounds = UiBounds::default();
        ui.operate(&renderer, &mut bounds);
        if populated {
            let name = bounds.label("atlas");
            assert!(name.width > 0. && name.x + name.width <= size.width);
            assert!(
                matches!(click_at(&mut ui, &mut renderer, name.center()).as_slice(),
                [Message::PickedProject(project, ProjectSource::Picker { name: Some(r), .. })]
                    if project == &path && r.contains(name.center()))
            );
        }
        assert!(bounds.labels.iter().any(|(_, label)| {
            label.width > 0.
                && matches!(
                    click_at(&mut ui, &mut renderer, label.center()).as_slice(),
                    [Message::AddProject]
                )
        }));
    }
}

#[tokio::test]
async fn compact_project_rows_route_clicks_and_restore_stashed_projects() {
    use iced_runtime::{UserInterface, user_interface::Cache};
    let mut app = app();
    app.account = Some("fixture account".into());
    app.catalog.projects = [
        "Alpha project",
        "Beta project",
        "Stashed project",
        "A long project name with asymmetric Unicode λ that must remain on a single row even in a narrow picker",
    ]
    .into_iter()
    .enumerate()
    .map(|(i, name)| Project {
        path: PathBuf::from(format!("/workspace-{i}/client")),
        display_name: Some(name.into()),
        favorite: i == 1,
        stashed: i == 2,
    })
    .collect();
    let mut renderer = header_renderer();
    let (width, height) = (600., 204.);
    let mut ui = UserInterface::build(
        pointer_input(app.new_session(), false, app.chat_selection.clone()),
        iced::Size::new(width, height),
        Cache::new(),
        &mut renderer,
    );
    let mut bounds = UiBounds::default();
    ui.operate(&renderer, &mut bounds);
    let alpha = bounds.label("Alpha project");
    let beta = bounds.label("Beta project");
    assert!(beta.y < alpha.y, "favorites remain first");
    assert!(alpha.x >= 0. && alpha.x + alpha.width <= width);
    let long = bounds.label(&app.catalog.projects[3].name());
    assert_eq!(long.height, alpha.height, "long names must not grow a row");
    assert!(long.x + long.width <= width);
    assert!(
        !bounds
            .labels
            .iter()
            .any(|(label, _)| label == "Stashed project")
    );
    assert!(
        matches!(click_at(&mut ui, &mut renderer, beta.center()).as_slice(),
        [Message::PickedProject(path, _)] if path == Path::new("/workspace-1/client"))
    );
    let star = bounds.rightmost_control_at(beta.center_y());
    assert!(
        matches!(click_at(&mut ui, &mut renderer, star.center()).as_slice(),
        [Message::Favorite(path)] if path == Path::new("/workspace-1/client"))
    );
    let mut messages = Vec::new();
    ui.update(
        &[iced::Event::Mouse(mouse::Event::ButtonPressed(
            mouse::Button::Right,
        ))],
        mouse::Cursor::Available(alpha.center()),
        &mut renderer,
        &mut iced::advanced::clipboard::Null,
        &mut messages,
    );
    assert!(matches!(messages.as_slice(),
        [Message::ProjectMenu(path, position)] if path == Path::new("/workspace-0/client") && *position == alpha.center()));
    let folder = bounds.label("/workspace-0");
    assert!(folder.x >= alpha.x + alpha.width);
    let offset = iced::Vector::new(0., 37.);
    ui.update(
        &[iced::Event::Mouse(mouse::Event::WheelScrolled {
            delta: mouse::ScrollDelta::Pixels {
                x: 0.,
                y: -offset.y,
            },
        })],
        mouse::Cursor::Available(alpha.center()),
        &mut renderer,
        &mut iced::advanced::clipboard::Null,
        &mut Vec::new(),
    );
    let picked = click_at(&mut ui, &mut renderer, folder.center() - offset);
    let [Message::PickedProject(path, ProjectSource::Picker { badge, name })] = picked.as_slice()
    else {
        panic!("unexpected picker action: {picked:?}");
    };
    assert_eq!(path, Path::new("/workspace-0/client"));
    assert!(name.unwrap().contains(alpha.center() - offset));
    assert!(
        badge
            .unwrap()
            .contains(bounds.label(&project_initials("Alpha project")).center() - offset)
    );
    drop(ui);

    dispatch(&mut app, Message::ToggleStashed).await;
    assert!(
        displayed_text(app.new_session(), iced::Size::new(500., 700.)).contains("Stashed project")
    );
    dispatch(
        &mut app,
        Message::ProjectMenu(
            PathBuf::from("/workspace-2/client"),
            iced::Point::new(300., 200.),
        ),
    )
    .await;
    assert!(app.context_menu.is_some());
    dispatch(
        &mut app,
        Message::StashProject(PathBuf::from("/workspace-2/client")),
    )
    .await;
    assert!(app.context_menu.is_none());
    assert!(!app.catalog.projects[2].stashed);
}

#[tokio::test]
async fn session_menu_targets_the_clicked_session_and_releases_deleted_output() {
    let mut app = app();
    let path = app.smoke_dir.clone().unwrap();
    stored_session(&mut app, path.clone()).await;
    let first = app.selected.clone().unwrap();
    stored_session(&mut app, path).await;
    let second = app.selected.clone().unwrap();
    let h = app.harness.as_ref().unwrap().clone();
    let tool = |id: &str| Entry {
        id: id.into(),
        text: String::new(),
        kind: EntryKind::Tool {
            name: "exec".into(),
            input: "code".into(),
            output: "long output".repeat(10000),
            complete: true,
            failed: false,
            command_status: None,
            cell_id: None,
            parent: None,
            media: vec![],
            web: None,
        },
    };
    h.edit(&first, |s| s.entries.push(tool("long-tool")))
        .unwrap();
    h.edit(&second, |s| s.entries.push(tool("second-tool")))
        .unwrap();
    dispatch(&mut app, Message::Select(first.clone())).await;
    dispatch(&mut app, Message::ToggleEntry("long-tool".into())).await;
    assert!(app.outputs.contains_key("long-tool"));
    dispatch(&mut app, Message::ToggleEntry("long-tool".into())).await;
    assert!(!app.outputs.contains_key("long-tool"));
    dispatch(&mut app, Message::ToggleEntry("long-tool".into())).await;
    dispatch(&mut app, Message::Select(second.clone())).await;
    assert!(app.outputs.is_empty());
    let menu = Message::SessionMenu(first.clone(), iced::Point::new(120., 230.));
    dispatch(&mut app, menu.clone()).await;
    dispatch(
        &mut app,
        Message::Editor(text_editor::Action::Edit(text_editor::Edit::Insert('x'))),
    )
    .await;
    assert!(app.editor.text().is_empty());
    dispatch(&mut app, Message::Rename(first.clone())).await;
    dispatch(
        &mut app,
        Message::ModalInput("Renamed other session".into()),
    )
    .await;
    dispatch(&mut app, Message::Confirm).await;
    assert_eq!(app.selected.as_deref(), Some(second.as_str()));
    assert_eq!(
        h.load(&first).unwrap().snapshot().title,
        "Renamed other session"
    );
    dispatch(&mut app, menu.clone()).await;
    assert_eq!(
        copied_text(app.update(Message::CopySessionId(first.clone()))).await,
        first
    );
    assert!(app.context_menu.is_none());
    assert_eq!(app.selected.as_deref(), Some(second.as_str()));
    dispatch(&mut app, menu.clone()).await;
    dispatch(&mut app, Message::CloseMenu).await;
    assert!(app.context_menu.is_none());
    dispatch(&mut app, Message::ToggleEntry("second-tool".into())).await;
    assert!(app.outputs.contains_key("second-tool"));
    dispatch(&mut app, menu).await;
    let unrelated = "missing file";
    dispatch(&mut app, Message::External(Err(unrelated.into()))).await;
    dispatch(&mut app, Message::Delete(first.clone())).await;
    assert!(matches!(
        &app.modal,
        Some(Modal::Delete { session, error: None }) if session.id == first
    ));
    dispatch(
        &mut app,
        Message::Deleted(first.clone(), Err("busy".into())),
    )
    .await;
    assert!(matches!(
        &app.modal,
        Some(Modal::Delete { error: Some(_), .. })
    ));
    assert_eq!(app.error.as_deref(), Some(unrelated));
    dispatch(&mut app, Message::ErrorDismiss).await;
    dispatch(&mut app, Message::Confirm).await;
    assert!(h.get(&first).is_none());
    assert_eq!(app.selected.as_deref(), Some(second.as_str()));
    assert!(app.outputs.contains_key("second-tool"));
    dispatch(
        &mut app,
        Message::Editor(text_editor::Action::Edit(text_editor::Edit::Insert('d'))),
    )
    .await;
    dispatch(&mut app, Message::Delete(second)).await;
    dispatch(&mut app, Message::Confirm).await;
    assert!(app.selected.is_none());
    assert!(app.outputs.is_empty());
    assert!(app.editor.text().is_empty());
    assert!(app.error.is_none());
}

#[tokio::test]
async fn dismissed_project_operations_cannot_update_a_new_modal() {
    let mut app = app();
    dispatch(&mut app, Message::AddProject).await;
    let request = app.project_request;
    dispatch(&mut app, Message::Dismiss).await;
    dispatch(&mut app, Message::AddProject).await;
    let before = app.modal_input.clone();
    let late = PathBuf::from("/stale-picker-result");
    dispatch(&mut app, Message::Folder(request, Some(late.clone()))).await;
    dispatch(&mut app, Message::ProjectResolved(request, Ok(late))).await;
    assert_eq!(app.modal_input, before);
    assert!(matches!(app.modal, Some(Modal::AddProject)));
    assert!(app.catalog.projects.is_empty());
}

#[tokio::test]
async fn project_palette_completes_folders_and_adds_the_selected_target() {
    use keyboard::key::Named;
    let mut app = app();
    let home = tempfile::tempdir().unwrap();
    let work = home.path().join("Work");
    let target = home.path().join("My project");
    for path in [
        &target,
        &work,
        &home.path().join("Artwork"),
        &work.join(".atlas"),
        &work.join("atlas"),
    ] {
        std::fs::create_dir(path).unwrap();
    }
    std::fs::write(home.path().join("wood.txt"), "").unwrap();
    std::os::unix::fs::symlink(&target, work.join("atlas-web")).unwrap();

    let open = app.open_add_project(Some(home.path().to_owned()));
    drain(&mut app, open).await;
    assert_eq!(app.modal_input, "~/");
    dispatch(&mut app, Message::ModalInput("~/wo".into())).await;
    dispatch(&mut app, footer_key(Named::Tab)).await;
    assert_eq!(app.modal_input, "~/Work/");
    dispatch(&mut app, footer_key(Named::ArrowDown)).await;
    dispatch(&mut app, footer_key(Named::Tab)).await;
    assert_eq!(app.modal_input, "~/Work/atlas/");

    dispatch(&mut app, Message::ModalInput("~/Work/.at".into())).await;
    let size = Size::new(860., 560.);
    let mut renderer = header_renderer();
    let mut cache = Default::default();
    drive_ui_messages(
        App::add_project_view,
        &mut app,
        &mut renderer,
        &mut cache,
        size,
        vec![footer_key(Named::Tab)],
    )
    .await;
    assert_eq!(app.modal_input, "~/Work/.atlas/");
    dispatch(&mut app, Message::ModalInput("~/Work/at".into())).await;

    let events = [Named::ArrowDown, Named::Enter].map(|key| {
        let Message::Event(event) = footer_key(key) else {
            unreachable!()
        };
        event
    });
    let mut messages = Vec::new();
    iced_runtime::UserInterface::build(app.add_project_view(), size, cache, &mut renderer).update(
        &events,
        mouse::Cursor::Unavailable,
        &mut renderer,
        &mut iced::advanced::clipboard::Null,
        &mut messages,
    );
    for message in messages.into_iter().chain(events.map(Message::Event)) {
        dispatch(&mut app, message).await;
    }
    assert!(app.modal.is_none());
    assert_eq!(app.catalog.projects[0].path, target);
}

#[tokio::test]
async fn project_palette_uses_latest_input_when_directory_results_arrive_out_of_order() {
    use keyboard::key::Named;
    let mut app = app();
    let home = tempfile::tempdir().unwrap();
    for dir in ["old/apple", "new/anchor", "new/apple", "new/apple tree"] {
        std::fs::create_dir_all(home.path().join(dir)).unwrap();
    }
    let open = app.open_add_project(Some(home.path().to_owned()));
    drain(&mut app, open).await;
    let old = app.update(Message::ModalInput("~/old/a".into()));
    let new = app.update(Message::ModalInput("~/new/a".into()));
    dispatch(&mut app, Message::ModalInput("~/new/ap".into())).await;
    dispatch(&mut app, footer_key(Named::ArrowDown)).await;
    dispatch(&mut app, footer_key(Named::Enter)).await;
    drain(&mut app, old).await;
    drain(&mut app, new).await;
    assert_eq!(
        app.catalog.projects[0].path,
        home.path().join("new/apple tree")
    );
}

#[tokio::test]
async fn project_palette_can_retry_a_missing_directory_without_retyping_the_path() {
    let mut app = app();
    let home = tempfile::tempdir().unwrap();
    let open = app.open_add_project(Some(home.path().to_owned()));
    drain(&mut app, open).await;
    dispatch(&mut app, Message::ModalInput("~/mounted/pr".into())).await;
    std::fs::create_dir_all(home.path().join("mounted/project")).unwrap();
    dispatch(&mut app, footer_key(keyboard::key::Named::Tab)).await;
    dispatch(&mut app, Message::Confirm).await;
    assert_eq!(
        app.catalog.projects[0].path,
        home.path().join("mounted/project")
    );
}
