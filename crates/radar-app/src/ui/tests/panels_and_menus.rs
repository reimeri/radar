use super::*;

#[tokio::test]
async fn launcher_opens_panels_independently_of_persistent_shortcuts() {
    let mut app = app();
    let size = Size::new(app.window_width, app.window_height);
    let mut renderer = header_renderer();
    let mut click = |app: &App, point| {
        let mut ui =
            iced_runtime::UserInterface::build(app.view(), size, Default::default(), &mut renderer);
        click_at(&mut ui, &mut renderer, point)
    };
    dispatch(&mut app, Message::ShowPanelMenu).await;
    assert!(matches!(app.context_menu, Some(ContextMenu::Panels(_))));
    dispatch(&mut app, Message::TogglePanelPin(PanelShortcut::Notes)).await;
    assert!(matches!(app.context_menu, Some(ContextMenu::Panels(_))));
    assert!(app.right_panel.is_none());
    let saved = app.harness.as_ref().unwrap().store.load().unwrap().0;
    assert_eq!(saved.pinned_panels, [PanelShortcut::Notes].into());

    let menu = ui_bounds(app.view(), size);
    let agents = menu.label("Agents").center();
    let [open] = click(&app, agents).try_into().unwrap();
    dispatch(&mut app, open).await;
    assert!(app.context_menu.is_none());
    assert!(app.right_panel == Some(RightPanel::Agents));
    assert_eq!(app.catalog.pinned_panels, [PanelShortcut::Notes].into());

    dispatch(&mut app, Message::CloseRightPanel).await;
    dispatch(&mut app, Message::Notes(crate::ui::notes::Action::Toggle)).await;
    assert!(app.right_panel == Some(RightPanel::Notes));

    dispatch(&mut app, Message::ShowPanelMenu).await;
    dispatch(&mut app, Message::TogglePanelPin(PanelShortcut::Notes)).await;
    dispatch(&mut app, footer_key(keyboard::key::Named::Escape)).await;
    assert!(app.context_menu.is_none());
    assert!(app.right_panel == Some(RightPanel::Notes));
    assert!(
        app.harness
            .as_ref()
            .unwrap()
            .store
            .load()
            .unwrap()
            .0
            .pinned_panels
            .is_empty()
    );
}

#[tokio::test]
async fn keyboard_launcher_respects_session_availability_and_shutdown() {
    use keyboard::key::Named;
    let mut app = app();
    let dir = app.smoke_dir.clone().unwrap();
    stored_session(&mut app, dir).await;
    let session = app.selected.clone().unwrap();
    let buttons: Vec<_> = app.panel_buttons().map(|b| b.kind).collect();
    assert!(buttons.len() >= 2);
    let (first, second) = (buttons[0], buttons[1]);
    for key in [Named::F4, Named::Space, Named::ArrowDown, Named::Enter] {
        dispatch(&mut app, footer_key(key)).await;
    }
    assert!(app.panel_buttons().any(|b| b.kind == second && b.open));
    assert!(app.catalog.pinned_panels.contains(&first));
    dispatch(&mut app, Message::New).await;
    dispatch(&mut app, footer_key(Named::F4)).await;
    let menu_labels = |app: &App| displayed_text(app.panel_menu(None), Size::new(300., 400.));
    assert!(
        !app.panel_buttons()
            .any(|b| b.kind == PanelShortcut::Browser)
    );
    assert!(!menu_labels(&app).contains("Browser"));
    dispatch(&mut app, footer_key(Named::Escape)).await;
    dispatch(&mut app, Message::Select(session)).await;
    assert!(
        app.panel_buttons()
            .any(|b| b.kind == PanelShortcut::Browser)
    );
    assert!(menu_labels(&app).contains("Browser"));
    assert!(app.catalog.pinned_panels.contains(&first));
}

#[tokio::test]
async fn context_menu_icons_keep_labels_aligned_and_actions_reachable() {
    let mut app = app();
    let project = PathBuf::from("/icon-menu-project");
    app.catalog.projects = vec![Project {
        path: project.clone(),
        display_name: None,
        favorite: false,
        stashed: false,
    }];
    let mut renderer = header_renderer();
    for (width, height) in [(900., 620.), (360., 280.)] {
        app.window_width = width;
        app.window_height = height;
        for kind in 0..3 {
            app.catalog.projects[0].stashed = kind == 2;
            let target = if kind == 0 {
                MenuTarget::Session("icon-menu-session".into())
            } else {
                MenuTarget::Project(project.clone())
            };
            app.context_menu = None;
            let base_bounds = ui_bounds(app.view(), Size::new(width, height));
            let base_labels: std::collections::HashSet<&str> = base_bounds
                .labels
                .iter()
                .map(|(label, _)| label.as_str())
                .collect();

            app.context_menu = Some(ContextMenu::At(
                target,
                iced::Point::new(width - 1., height - 1.),
            ));
            let mut ui = iced_runtime::UserInterface::build(
                app.view(),
                iced::Size::new(width, height),
                iced_runtime::user_interface::Cache::new(),
                &mut renderer,
            );
            let mut bounds = UiBounds::default();
            ui.operate(&renderer, &mut bounds);
            let mut dispatched = Vec::new();
            for (label, rect) in &bounds.labels {
                if base_labels.contains(label.as_str()) {
                    continue;
                }
                let messages = click_at(&mut ui, &mut renderer, rect.center());
                let is_menu_action = messages.iter().any(|msg| {
                    matches!(
                        msg,
                        Message::Rename(_)
                            | Message::CopySessionId(_)
                            | Message::Delete(_)
                            | Message::RenameProject(_)
                            | Message::StashProject(_)
                            | Message::DeleteProject(_)
                    )
                });
                if is_menu_action {
                    assert!(
                        rect.x >= 0.
                            && rect.x + rect.width <= width
                            && rect.y >= 0.
                            && rect.y + rect.height <= height,
                        "menu {kind} {label}: {rect:?} clipped in {width}x{height}"
                    );
                    dispatched.extend(messages);
                }
            }
            if kind == 0 {
                assert!(
                    dispatched
                        .iter()
                        .any(|m| matches!(m, Message::Rename(id) if id == "icon-menu-session"))
                );
                assert!(
                    dispatched.iter().any(
                        |m| matches!(m, Message::CopySessionId(id) if id == "icon-menu-session")
                    )
                );
                assert!(
                    dispatched
                        .iter()
                        .any(|m| matches!(m, Message::Delete(id) if id == "icon-menu-session"))
                );
            } else {
                assert!(
                    dispatched
                        .iter()
                        .any(|m| matches!(m, Message::RenameProject(p) if p == &project))
                );
                assert!(
                    dispatched
                        .iter()
                        .any(|m| matches!(m, Message::StashProject(p) if p == &project))
                );
                assert!(
                    dispatched
                        .iter()
                        .any(|m| matches!(m, Message::DeleteProject(p) if p == &project))
                );
            }
        }
    }
}

#[tokio::test]
async fn modal_backdrop_masks_controls_but_keeps_dialog_interactive() {
    use iced_runtime::{
        UserInterface,
        user_interface::{Cache, State},
    };
    let mut app = app();
    app.right_panel = Some(RightPanel::Settings);
    app.modal = Some(Modal::Quit);
    let mut renderer = header_renderer();
    let size = iced::Size::new(app.window_width, app.window_height);
    let mut ui = UserInterface::build(app.view(), size, Cache::new(), &mut renderer);
    let mut bounds = UiBounds::default();
    ui.operate(&renderer, &mut bounds);
    let covered = bounds.top_rail_control(size.width).center();
    let confirm = bounds.label("Stop and quit").center();
    for (point, interaction) in [
        (covered, mouse::Interaction::Idle),
        (confirm, mouse::Interaction::Pointer),
    ] {
        let (state, _) = ui.update(
            &[iced::Event::Mouse(mouse::Event::CursorMoved {
                position: point,
            })],
            mouse::Cursor::Available(point),
            &mut renderer,
            &mut iced::advanced::clipboard::Null,
            &mut Vec::new(),
        );
        assert!(
            matches!(state, State::Updated { mouse_interaction, .. } if mouse_interaction == interaction),
            "{state:?}"
        );
    }
    assert!(matches!(
        click_at(&mut ui, &mut renderer, covered).as_slice(),
        [Message::Dismiss]
    ));
    assert!(matches!(
        click_at(&mut ui, &mut renderer, confirm).as_slice(),
        [Message::Confirm]
    ));
}

#[tokio::test]
async fn context_menu_outside_click_activates_controls_and_retargets_menu() {
    use iced_runtime::{UserInterface, user_interface::Cache};
    let mut app = app();
    app.account = Some("fixture account".into());
    let project = PathBuf::from("/outside-click-project");
    app.catalog.projects = vec![Project {
        path: project.clone(),
        display_name: Some("Outside click project".into()),
        favorite: false,
        stashed: false,
    }];
    let mut renderer = header_renderer();
    let size = iced::Size::new(app.window_width, app.window_height);
    for target in [
        MenuTarget::Session("context-session".into()),
        MenuTarget::Project(project.clone()),
    ] {
        app.context_menu = Some(ContextMenu::At(target, iced::Point::ORIGIN));
        app.right_panel = Some(RightPanel::Settings);
        let mut ui = UserInterface::build(app.view(), size, Cache::new(), &mut renderer);
        let mut bounds = UiBounds::default();
        ui.operate(&renderer, &mut bounds);
        let close = bounds.top_rail_control(size.width);
        let messages = click_at(&mut ui, &mut renderer, close.center());
        assert!(
            matches!(
                messages.as_slice(),
                [Message::CloseMenu, Message::CloseRightPanel]
            ),
            "{messages:?}"
        );
        drop(ui);
        let original = app.context_menu.clone();
        for message in messages {
            dispatch(&mut app, message).await;
        }
        assert!(app.context_menu.is_none());
        assert!(app.right_panel != Some(RightPanel::Settings));

        app.context_menu = original;
        let mut ui = UserInterface::build(app.view(), size, Cache::new(), &mut renderer);
        let mut bounds = UiBounds::default();
        ui.operate(&renderer, &mut bounds);
        let point = bounds.label("Outside click project").center();
        let mut messages = Vec::new();
        ui.update(
            &[iced::Event::Mouse(mouse::Event::ButtonPressed(
                mouse::Button::Right,
            ))],
            mouse::Cursor::Available(point),
            &mut renderer,
            &mut iced::advanced::clipboard::Null,
            &mut messages,
        );
        assert!(
            matches!(messages.as_slice(),
            [Message::CloseMenu, Message::ProjectMenu(path, position)]
            if path == &project && *position == point),
            "{messages:?}"
        );
        drop(ui);
        for message in messages {
            dispatch(&mut app, message).await;
        }
        assert!(matches!(&app.context_menu,
            Some(ContextMenu::At(MenuTarget::Project(path), position)) if path == &project && *position == point));
    }
}

#[tokio::test]
async fn divider_drag_targets_straddle_flush_panel_edges() {
    let mut app = app();
    let (left, right) = (237., 309.);
    app.catalog.settings.sidebar_width = left;
    app.catalog.settings.settings_width = right;
    app.right_panel = Some(RightPanel::Settings);
    let size = Size::new(app.window_width, app.window_height);
    let mut renderer = header_renderer();
    let mut ui =
        iced_runtime::UserInterface::build(app.view(), size, Default::default(), &mut renderer);
    for (edge, right_side) in [(left, false), (size.width - RAIL_WIDTH - right, true)] {
        let messages = click_at(&mut ui, &mut renderer, iced::Point::new(edge, 4.));
        assert!(
            messages
                .iter()
                .any(|msg| matches!(msg, Message::ResizeStart(r, _) if *r == right_side)),
            "pressing on divider should start resize (right={right_side})"
        );
        for away in [edge - DIVIDER_HIT_WIDTH * 2., edge + DIVIDER_HIT_WIDTH * 2.] {
            let messages = click_at(&mut ui, &mut renderer, iced::Point::new(away, 4.));
            assert!(
                !messages
                    .iter()
                    .any(|msg| matches!(msg, Message::ResizeStart(r, _) if *r == right_side)),
                "pressing away from divider should not start resize (right={right_side})"
            );
        }
    }
}

#[tokio::test]
async fn resizing_uses_press_position_and_saves_both_panel_widths() {
    let mut app = app();
    app.catalog.settings.sidebar_width = 260.;
    app.catalog.settings.settings_width = 340.;
    for (right, start, end) in [(false, 262., 315.), (true, 808., 777.)] {
        dispatch(
            &mut app,
            Message::ResizeStart(right, iced::Point::new(start, 50.)),
        )
        .await;
        dispatch(
            &mut app,
            Message::Event(iced::Event::Mouse(mouse::Event::CursorMoved {
                position: iced::Point::new(end, 70.),
            })),
        )
        .await;
        dispatch(
            &mut app,
            Message::Event(iced::Event::Mouse(mouse::Event::ButtonReleased(
                mouse::Button::Left,
            ))),
        )
        .await;
        assert!(app.drag.is_none());
    }
    assert_eq!(app.catalog.settings.sidebar_width, 313.);
    assert_eq!(app.catalog.settings.settings_width, 371.);
    let (saved, _, _) = app.harness.as_ref().unwrap().store.load().unwrap();
    assert_eq!(saved.settings.sidebar_width, 313.);
    assert_eq!(saved.settings.settings_width, 371.);
}

#[tokio::test]
async fn right_panel_resizes_from_its_visible_width_up_to_half_the_window() {
    let mut app = app();
    app.window_width = 1920.;
    app.right_panel = Some(RightPanel::Browser);
    app.browser.expanded = true;
    let cap = app.max_panel_width();
    assert_eq!(app.panel_width(), cap);

    let start_drag = |x| Message::ResizeStart(true, iced::Point::new(x, 50.));
    let move_to = |x| {
        Message::Event(iced::Event::Mouse(mouse::Event::CursorMoved {
            position: iced::Point::new(x, 50.),
        }))
    };
    let divider = app.window_width - cap - RAIL_WIDTH;
    dispatch(&mut app, start_drag(divider)).await;
    dispatch(&mut app, move_to(divider + 80.)).await;
    assert_eq!(app.panel_width(), cap - 80.);
    dispatch(&mut app, move_to(divider - 120.)).await;
    assert_eq!(app.panel_width(), cap);
    dispatch(
        &mut app,
        Message::Event(iced::Event::Mouse(mouse::Event::ButtonReleased(
            mouse::Button::Left,
        ))),
    )
    .await;
    let (saved, _, _) = app.harness.as_ref().unwrap().store.load().unwrap();
    assert_eq!(saved.settings.settings_width, cap);

    app.window_width = 1000.;
    let cap = app.max_panel_width();
    let divider = app.window_width - cap - RAIL_WIDTH;
    assert_eq!(app.panel_width(), cap);
    dispatch(&mut app, start_drag(divider)).await;
    dispatch(&mut app, move_to(divider + 25.)).await;
    assert_eq!(app.panel_width(), cap - 25.);

    app.window_width = 860.;
    assert!(app.center_dimensions().1 >= MIN_CHAT_WIDTH);
    assert!(app.sidebar_width() >= MIN_SIDEBAR_WIDTH);
    assert!(app.panel_width() >= MIN_PANEL_WIDTH);
    app.window_width = 1920.;
    assert!(app.panel_width() > MIN_PANEL_WIDTH);
}

#[tokio::test]
async fn spelling_menu_scrolls_after_five_single_line_suggestions() {
    let mut app = app();
    let mut words: Vec<_> = (0..12).map(|i| format!("suggestion-{i}")).collect();
    words[1] = "a very long spelling suggestion that cannot fit on one line in the menu".into();
    let target = spellcheck::Target {
        revision: app.spellcheck.draft.revision(),
        mark: spellcheck::Mark {
            line: 0,
            bytes: 0..1,
        },
    };
    app.context_menu = Some(ContextMenu::At(
        MenuTarget::Spelling(target, Some(words.clone())),
        iced::Point::ORIGIN,
    ));
    let mut renderer = header_renderer();
    let mut ui = iced_runtime::UserInterface::build(
        app.view(),
        iced::Size::new(app.window_width, app.window_height),
        iced_runtime::user_interface::Cache::new(),
        &mut renderer,
    );
    let mut bounds = UiBounds::default();
    ui.operate(&renderer, &mut bounds);
    let first = bounds.label(&words[0]);
    let long = bounds.label(&words[1]);
    assert_eq!(long.height, first.height);
    let clickable_before: Vec<_> = (0..words.len())
        .filter(|&i| {
            matches!(
                click_at(&mut ui, &mut renderer, bounds.label(&words[i]).center()).as_slice(),
                [Message::CorrectSpelling(_, idx)] if *idx == i
            )
        })
        .collect();
    let last_visible = *clickable_before
        .last()
        .expect("initial suggestions must be clickable");
    assert!(
        last_visible < words.len() - 1,
        "long suggestion list should overflow and clip later rows"
    );
    assert!(
        !click_at(
            &mut ui,
            &mut renderer,
            bounds.label(words.last().unwrap()).center(),
        )
        .iter()
        .any(|m| matches!(m, Message::CorrectSpelling(..)))
    );
    let anchor = bounds.label(&words[last_visible]).center();
    let mut messages = Vec::new();
    ui.update(
        &[iced::Event::Mouse(mouse::Event::WheelScrolled {
            delta: mouse::ScrollDelta::Pixels {
                x: 0.,
                y: -app.window_height,
            },
        })],
        mouse::Cursor::Available(anchor),
        &mut renderer,
        &mut iced::advanced::clipboard::Null,
        &mut messages,
    );
    assert!(!messages.iter().any(|m| matches!(m, Message::CloseMenu)));
    assert!(matches!(
        click_at(&mut ui, &mut renderer, anchor).as_slice(),
        [Message::CorrectSpelling(_, idx)] if *idx > last_visible
    ));
}

#[tokio::test]
async fn reopening_before_exit_finishes_does_not_restore_dismissed_focus() {
    let mut app = app();
    let size = Size::new(app.window_width, app.window_height);
    let mut renderer = header_renderer();
    let mut cache = Default::default();
    let address = iced::advanced::widget::Id::new("browser-location");
    app.set_right_panel(Some(RightPanel::Browser));
    settle_panel(&mut app);
    for first_open in [true, false] {
        let mut ui = iced_runtime::UserInterface::build(app.view(), size, cache, &mut renderer);
        if first_open {
            ui.operate(
                &renderer,
                &mut iced::advanced::widget::operation::focusable::focus::<()>(address.clone()),
            );
        }
        let mut bounds = UiBounds::default();
        ui.operate(&renderer, &mut bounds);
        assert!(bounds.browser_field.is_some());
        assert_eq!(bounds.focused.as_ref() == Some(&address), first_open);
        cache = ui.into_cache();
        if first_open {
            app.set_right_panel(None);
            app.set_right_panel(Some(RightPanel::Browser));
        }
    }
}
