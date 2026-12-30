use super::*;

#[tokio::test]
async fn sidebar_header_centers_only_favorites_and_opens_draft_in_clicked_project() {
    let mut app = app();
    let path = app.smoke_dir.clone().unwrap().join("favorite-project");
    app.catalog.projects = vec![
        Project {
            path: PathBuf::from("/not-starred"),
            favorite: false,
            display_name: None,
            stashed: false,
        },
        Project {
            path: path.clone(),
            favorite: true,
            display_name: None,
            stashed: false,
        },
    ];
    let mut renderer = header_renderer();
    let create = {
        let mut ui = iced_runtime::UserInterface::build(
            pointer_input(app.sidebar_header(), false, app.chat_selection.clone()),
            iced::Size::new(346., 100.),
            iced_runtime::user_interface::Cache::new(),
            &mut renderer,
        );
        let mut bounds = UiBounds::default();
        ui.operate(&renderer, &mut bounds);
        let hidden = project_initials("not-starred");
        assert!(!bounds.labels.iter().any(|(text, _)| text == &hidden));
        let favorite = project_initials(&path.file_name().unwrap().to_string_lossy());
        let point = bounds.label(&favorite).center();
        let messages = click_at(&mut ui, &mut renderer, point);
        assert!(matches!(messages.as_slice(),
            [Message::PickedProject(p, ProjectSource::Shortcut(badge))]
                if p == &path && badge.contains(point)));
        messages.into_iter().next().unwrap()
    };
    dispatch(&mut app, create.clone()).await;
    assert_eq!(app.current().unwrap().project, path);
    assert!(app.selected.is_none());
    assert!(app.sessions.is_empty());
    dispatch(&mut app, Message::New).await;
    assert!(app.current().is_none());

    let other = app.smoke_dir.clone().unwrap();
    stored_session(&mut app, other).await;
    dispatch(&mut app, create).await;
    assert_eq!(app.current().unwrap().project, path);
    assert!(app.selected.is_none());
    assert_eq!(app.sessions.len(), 1);
}

#[tokio::test]
async fn sidebar_favorites_scroll_without_moving_header_controls() {
    let mut app = app();
    app.catalog.projects = (0..12)
        .map(|i| {
            let name = match i {
                0 => "/alpha-first".into(),
                11 => "/zulu-last".into(),
                _ => format!("/mid-{i}"),
            };
            Project {
                path: PathBuf::from(name),
                favorite: true,
                display_name: None,
                stashed: false,
            }
        })
        .collect();
    let mut renderer = header_renderer();
    let mut ui = iced_runtime::UserInterface::build(
        pointer_input(app.sidebar_header(), false, app.chat_selection.clone()),
        iced::Size::new(160., 100.),
        iced_runtime::user_interface::Cache::new(),
        &mut renderer,
    );
    let mut bounds = UiBounds::default();
    ui.operate(&renderer, &mut bounds);
    let favorites = bounds.scroll("favorite-projects");
    let first = bounds.label(&project_initials("alpha-first"));
    let search = bounds
        .containers
        .iter()
        .filter(|r| r.x + r.width <= favorites.x)
        .min_by(|a, b| a.area().total_cmp(&b.area()))
        .expect("search control")
        .center();
    let new = bounds
        .containers
        .iter()
        .filter(|r| r.x >= favorites.x + favorites.width && r.x + r.width <= 160.)
        .min_by(|a, b| a.area().total_cmp(&b.area()))
        .expect("new control")
        .center();
    assert!(
        matches!(click_at(&mut ui, &mut renderer, first.center()).as_slice(),
            [Message::PickedProject(p, ProjectSource::Shortcut(badge))]
                if p == Path::new("/alpha-first") && badge.contains(first.center()))
    );
    ui.update(
        &[iced::Event::Mouse(mouse::Event::WheelScrolled {
            delta: mouse::ScrollDelta::Pixels { x: -1000., y: 0. },
        })],
        mouse::Cursor::Available(favorites.center()),
        &mut renderer,
        &mut iced::advanced::clipboard::Null,
        &mut Vec::new(),
    );
    let scrolled_last = iced::Point::new(
        favorites.x + favorites.width - first.width / 2.,
        favorites.center_y(),
    );
    assert!(
        matches!(click_at(&mut ui, &mut renderer, scrolled_last).as_slice(),
            [Message::PickedProject(p, ProjectSource::Shortcut(badge))]
                if p == Path::new("/zulu-last") && badge.contains(scrolled_last))
    );
    assert!(matches!(
        click_at(&mut ui, &mut renderer, search).as_slice(),
        [Message::ToggleSearch]
    ));
    assert!(matches!(
        click_at(&mut ui, &mut renderer, new).as_slice(),
        [Message::New]
    ));
}

#[tokio::test]
async fn sidebar_follows_top_but_preserves_browsing_anchor() {
    use iced::futures::StreamExt;
    use iced_runtime::{UserInterface, user_interface::Cache};

    async fn sync_scroll(app: &mut App, task: Task<Message>, cache: Cache) -> (Cache, f32) {
        let task = Task::batch(std::iter::once(task).chain(app.tasks.drain(..)));
        let mut renderer = header_renderer();
        let mut ui = UserInterface::build(
            app.sidebar(),
            iced::Size::new(346., 340.),
            cache,
            &mut renderer,
        );
        if let Some(mut actions) = iced_runtime::task::into_stream(task) {
            while let Some(action) = actions.next().await {
                if let iced_runtime::Action::Widget(mut operation) = action {
                    ui.operate(&renderer, operation.as_mut());
                }
            }
        }
        let mut bounds = UiBounds::default();
        ui.operate(&renderer, &mut bounds);
        (ui.into_cache(), bounds.scroll_y("sessions"))
    }

    let mut app = app();
    app.tasks.clear();
    app.sessions = (0..40)
        .map(|i| SessionSummary {
            has_async_question: false,
            origin: None,
            child: None,
            id: format!("sticky-session-{i}"),
            title: format!("Session {i}"),
            project: PathBuf::from("/project"),
            updated: 0,
            interrupted: false,
            needs_attention: false,
            unchecked_completion: false,
            filing: None,
        })
        .map(Arc::new)
        .collect();
    app.prepare_sidebar();
    let (mut cache, widget_y) = sync_scroll(&mut app, Task::none(), Cache::new()).await;
    assert_eq!(widget_y, 0.);

    let mut new = (*app.sessions[0]).clone();
    new.id = "new-session".into();
    new.needs_attention = true;
    app.sessions.insert(0, Arc::new(new));
    app.prepare_sidebar();
    let (next, widget_y) = sync_scroll(&mut app, Task::none(), cache).await;
    cache = next;
    assert!(app.sidebar_follow_top);
    assert_eq!(widget_y, 0.);

    let offset = app.sidebar_list.prefix(12) + 7.;
    let anchor = app.sidebar_list.order[12];
    let epoch = app.sidebar_epoch;
    let _ = app.update(Message::SidebarScroll(epoch, offset, 300.));
    assert!(!app.sidebar_follow_top);
    let task =
        widget::operation::scroll_to("sessions", scrollable::AbsoluteOffset { x: 0., y: offset });
    let (next, _) = sync_scroll(&mut app, task, cache).await;
    cache = next;

    let mut moved = app.sessions.pop().unwrap();
    Arc::make_mut(&mut moved).needs_attention = true;
    app.sessions.insert(0, moved);
    app.prepare_sidebar();
    let anchor_index = app
        .sidebar_list
        .order
        .iter()
        .position(|&id| id == anchor)
        .unwrap();
    let (next, moved_y) = sync_scroll(&mut app, Task::none(), cache).await;
    cache = next;
    assert!(moved_y > offset);
    assert!((moved_y - (app.sidebar_list.prefix(anchor_index) + 7.)).abs() < 1.);

    let _ = app.update(Message::SidebarScroll(epoch, 0., 300.));
    assert!(!app.sidebar_follow_top);
    let previous_height = app.sidebar_list.prefix(1) - app.sidebar_list.prefix(0);
    let task = app.update(Message::SidebarSize(
        app.sidebar_epoch,
        1,
        previous_height * 1.5,
    ));
    let (next, measured_y) = sync_scroll(&mut app, task, cache).await;
    cache = next;
    assert!(measured_y > moved_y);

    let _ = app.update(Message::SidebarScroll(app.sidebar_epoch, 0., 300.));
    assert!(app.sidebar_follow_top);
    for session in &mut app.sessions {
        Arc::make_mut(session).needs_attention = false;
    }
    app.prepare_sidebar();
    let (_, top_y) = sync_scroll(&mut app, Task::none(), cache).await;
    assert_eq!(top_y, 0.);
}

#[tokio::test]
async fn sidebar_search_focuses_filters_and_clears_on_close() {
    use iced::futures::StreamExt;
    let mut app = app();
    for (path, title, updated) in [("/alpha", "Zulu notes", 20), ("/beta", "Control", 10)] {
        stored_session(&mut app, PathBuf::from(path)).await;
        app.harness
            .as_ref()
            .unwrap()
            .edit(app.selected.as_ref().unwrap(), |s| {
                s.title = title.into();
                s.updated = updated;
            })
            .unwrap();
    }
    app.refresh();
    assert!(!app.search_active);
    let task = app.update(Message::ToggleSearch);
    assert!(app.search_active);
    let mut renderer = header_renderer();
    let input = {
        let mut ui = iced_runtime::UserInterface::build(
            app.sidebar_header(),
            iced::Size::new(346., 100.),
            iced_runtime::user_interface::Cache::new(),
            &mut renderer,
        );
        let mut actions = iced_runtime::task::into_stream(task).unwrap();
        while let Some(action) = actions.next().await {
            if let iced_runtime::Action::Widget(mut operation) = action {
                ui.operate(&renderer, operation.as_mut());
            }
        }
        let mut messages = Vec::new();
        ui.update(
            &[iced::Event::Keyboard(keyboard::Event::KeyPressed {
                key: keyboard::Key::Character("z".into()),
                modified_key: keyboard::Key::Character("z".into()),
                physical_key: keyboard::key::Physical::Code(keyboard::key::Code::KeyZ),
                location: keyboard::Location::Standard,
                modifiers: keyboard::Modifiers::empty(),
                text: Some("z".into()),
                repeat: false,
            })],
            mouse::Cursor::Unavailable,
            &mut renderer,
            &mut iced::advanced::clipboard::Null,
            &mut messages,
        );
        assert!(matches!(messages.as_slice(), [Message::Search(query)] if query == "z"));
        let mut bounds = UiBounds::default();
        ui.operate(&renderer, &mut bounds);
        assert!(matches!(
            click_at(&mut ui, &mut renderer, bounds.leftmost_control()).as_slice(),
            [Message::ToggleSearch]
        ));
        messages.into_iter().next().unwrap()
    };
    dispatch(&mut app, input).await;
    fn visible_titles(app: &App) -> Vec<&str> {
        app.sidebar_rows
            .iter()
            .filter_map(|row| match row {
                SidebarRow::Session(i, _) => Some(app.sessions[*i].title.as_str()),
                _ => None,
            })
            .collect()
    }
    assert_eq!(visible_titles(&app), ["Zulu notes"]);

    let h = app.harness.clone().unwrap();
    let beta = app.selected.clone().unwrap();
    h.edit(&beta, |s| s.title = "Zoë".into()).unwrap();
    dispatch(&mut app, Message::Changed).await;
    assert_eq!(visible_titles(&app), ["Zulu notes", "Zoë"]);
    h.edit(&beta, |s| s.updated = 30).unwrap();
    dispatch(&mut app, Message::Changed).await;
    assert_eq!(visible_titles(&app), ["Zoë", "Zulu notes"]);
    dispatch(&mut app, Message::Search("ZOË".into())).await;
    assert_eq!(visible_titles(&app), ["Zoë"]);
    h.edit(&beta, |s| s.title = "Control".into()).unwrap();
    dispatch(&mut app, Message::Changed).await;
    assert!(visible_titles(&app).is_empty());
    dispatch(&mut app, Message::Search("z".into())).await;
    assert_eq!(visible_titles(&app), ["Zulu notes"]);

    let epoch = app.sidebar_epoch;
    dispatch(&mut app, Message::SidebarScroll(epoch, 100., 300.)).await;
    assert!(!app.sidebar_follow_top);
    dispatch(&mut app, Message::ToggleSearch).await;
    assert!(!app.search_active);
    assert!(app.search.is_empty());
    assert_eq!(app.sidebar_list.offset, 0.);
    assert!(app.sidebar_follow_top);
    assert_eq!(visible_titles(&app), ["Control", "Zulu notes"]);
    dispatch(&mut app, Message::ToggleSearch).await;
    dispatch(&mut app, Message::Search("BETA".into())).await;
    assert_eq!(visible_titles(&app), ["Control"]);
    dispatch(&mut app, escape(false)).await;
    assert!(!app.search_active);
    assert!(app.search.is_empty());
    assert_eq!(visible_titles(&app), ["Control", "Zulu notes"]);
}

async fn assert_activity_clock(app: &App, expected: bool) {
    use iced::futures::{StreamExt, stream};
    use iced_runtime::futures::subscription;

    let messages = stream::select_all(
        subscription::into_recipes(app.subscription())
            .into_iter()
            .map(|recipe| recipe.stream(stream::pending().boxed())),
    );
    let mut ticks = messages.filter(|m| std::future::ready(matches!(m, Message::Tick)));
    let next = ticks.next();
    tokio::pin!(next);
    assert!(iced::futures::poll!(&mut next).is_pending());
    tokio::time::advance(ACTIVITY_INTERVAL * 3).await;
    assert_eq!(iced::futures::poll!(&mut next).is_ready(), expected);
}

#[tokio::test(start_paused = true)]
async fn hidden_background_turn_animates_only_when_shown_and_returns_when_finished() {
    let mut app = app();
    let root = app.smoke_dir.clone().unwrap();
    stored_session(&mut app, root.clone()).await;
    let mut session = Session::new(root, &app.catalog.settings);
    session.title = "Background task".into();
    session.updated = radar_core::store::now() - 5 * 3600;
    let h = app.harness.as_ref().unwrap().clone();
    h.flush().unwrap();
    let other = h.insert(session);
    let db = rusqlite::Connection::open(h.store.root().join("sessions.sqlite3")).unwrap();
    db.execute_batch("BEGIN IMMEDIATE").unwrap();
    h.start(&other.id, Settings::default()).unwrap();
    app.refresh();
    app.child_statuses
        .entry(other.id.clone())
        .or_default()
        .needs_attention = true;
    dispatch(&mut app, Message::HideWorking(true)).await;

    let sidebar = |app: &App| displayed_text(app.sidebar(), Size::new(320., 600.));
    assert!(!sidebar(&app).contains("Background task"));
    assert_activity_clock(&app, false).await;

    dispatch(
        &mut app,
        Message::ToggleCollapsed(CollapsedSection::Working),
    )
    .await;
    let shown = ui_bounds(app.sidebar(), Size::new(320., 600.)).labels;
    assert!(shown.iter().any(|(label, _)| label == "Background task"));
    assert!(shown.iter().any(|(label, _)| label == "5h"));
    assert_activity_clock(&app, true).await;

    dispatch(
        &mut app,
        Message::ToggleCollapsed(CollapsedSection::Working),
    )
    .await;
    dispatch(&mut app, Message::Select(other.id.clone())).await;
    assert_activity_clock(&app, true).await;
    h.stop(&other.id);
    db.execute_batch("ROLLBACK").unwrap();
    settle_turns(&h).await;
    dispatch(&mut app, Message::Changed).await;
    assert_eq!(sidebar_status(&app, &other.id), SessionStatus::Idle);
    assert_activity_clock(&app, false).await;
    assert!(sidebar(&app).contains("Background task"));
}
