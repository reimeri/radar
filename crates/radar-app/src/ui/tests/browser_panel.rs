use super::*;
use browser::Action;
use iced::advanced::Renderer as _;
use iced_runtime::{UserInterface, user_interface::Cache};

#[tokio::test]
async fn outside_mouse_presses_blur_browser_controls() {
    let mut app = app();
    dispatch(&mut app, Message::Account(Some("fixture account".into()))).await;
    let project = PathBuf::from("/divider-focus");
    app.catalog.projects.push(Project {
        path: project.clone(),
        display_name: Some("Focus test project".into()),
        favorite: false,
        stashed: false,
    });
    app.right_panel = Some(RightPanel::Browser);
    app.browser.mounted = Some("focus-test".into());
    let mut renderer = header_renderer();
    let mut ui = UserInterface::build(
        app.view(),
        Size::new(app.window_width, app.window_height),
        Cache::new(),
        &mut renderer,
    );
    ui.operate(
        &renderer,
        &mut iced::advanced::widget::operation::focusable::focus::<()>("browser-page".into()),
    );
    assert!(app.browser.page_focused());
    let mut bounds = UiBounds::default();
    ui.operate(&renderer, &mut bounds);
    let outside = bounds.label("Focus test project").center();
    let messages = click_at(&mut ui, &mut renderer, outside);
    assert!(
        messages
            .iter()
            .any(|m| matches!(m, Message::PickedProject(p, _) if p == &project)),
        "{messages:?}"
    );
    assert!(!app.browser.page_focused());

    let address = widget::Id::new("browser-location");
    ui.operate(
        &renderer,
        &mut iced::advanced::widget::operation::focusable::focus::<()>(address.clone()),
    );
    let mut bounds = UiBounds::default();
    ui.operate(&renderer, &mut bounds);
    assert_eq!(bounds.focused.as_ref(), Some(&address));
    let _ = click_at(&mut ui, &mut renderer, outside);
    let mut bounds = UiBounds::default();
    ui.operate(&renderer, &mut bounds);
    assert_ne!(bounds.focused.as_ref(), Some(&address));

    ui.operate(
        &renderer,
        &mut iced::advanced::widget::operation::focusable::focus::<()>("browser-page".into()),
    );
    drop(ui);
    assert!(app.browser.page_focused());
    app.browser.menu = Some(browser::Menu::More);
    let mut ui = UserInterface::build(
        app.view(),
        Size::new(app.window_width, app.window_height),
        Cache::new(),
        &mut renderer,
    );
    let mut messages = Vec::new();
    ui.update(
        &[iced::Event::Window(window::Event::Unfocused)],
        mouse::Cursor::Unavailable,
        &mut renderer,
        &mut iced::advanced::clipboard::Null,
        &mut messages,
    );
    assert!(!app.browser.page_focused());
}

async fn refresh_frame(app: &mut App) {
    let h = app.harness.clone().unwrap();
    let id = app.selected.clone().unwrap();
    let mut frames = browser::subscription(&(Updates(h), id));
    let frame = iced::futures::StreamExt::next(&mut frames).await.unwrap();
    dispatch(app, frame).await;
}

#[tokio::test]
#[ignore = "requires packaged CEF; run just browser-smoke"]
async fn native_browser_panel_renders_and_routes_input_after_session_switch() {
    let mut app = app();
    let root = app.smoke_dir.clone().unwrap();
    stored_session(&mut app, root.clone()).await;
    let first = app.selected.clone().unwrap();
    stored_session(&mut app, root).await;
    let second = app.selected.clone().unwrap();
    dispatch(&mut app, Message::Select(first.clone())).await;
    let b = app.harness.as_ref().unwrap().browser.clone();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let server = format!("http://{}", listener.local_addr().unwrap());
    let http = tokio::spawn(async move {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
        loop {
            let (mut socket, _) = listener.accept().await.unwrap();
            tokio::spawn(async move {
                let mut line = String::new();
                if BufReader::new(&mut socket)
                    .read_line(&mut line)
                    .await
                    .unwrap_or(0)
                    == 0
                {
                    return;
                }
                let html = r#"<body style="background:#de317a" onmousedown="if(event.button===2)window.right=true">
                    <input style="position:absolute;right:10px;top:10px;width:60px;height:40px" onkeydown="if(event.keyCode===46)window.bad=true; if(event.keyCode===120 && event.code==='F9')window.f9=true; if(event.keyCode===49 && event.code==='Digit1' && event.shiftKey)window.digit=true" oninput="document.title='typed:'+this.value; if(this.value==='!.' &amp;&amp; !window.bad &amp;&amp; window.right &amp;&amp; window.f9 &amp;&amp; window.digit)document.body.style.background='#30c974'">
                    <button style="position:absolute;left:65%;top:70%;width:80px;height:50px" onclick="document.body.style.background=window.hit?'red':'#31429a';window.hit=true">Open</button>
                    <a style="position:absolute;left:10px;top:80px" href="/other" onclick="event.preventDefault();getSelection().selectAllChildren(this)">Linked text</a>
                    <input style="position:absolute;left:10px;top:140px;height:40px" onmousemove="this.focus()" onfocus="document.title='moved'" oninput="document.title='other:'+this.value">"#;
                let _=socket.write_all(format!("HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Type: text/html\r\nContent-Length: {}\r\n\r\n{html}",html.len()).as_bytes()).await;
            });
        }
    });
    use iced::futures::{FutureExt, StreamExt};
    let (mut renderer, mut redraw) = crate::test_renderer::with_redraw(16.);
    let size = Size::new(1200., 800.);
    let mut cache = Cache::default();
    dispatch(&mut app, Message::Browser(Action::Toggle)).await;
    dispatch(
        &mut app,
        Message::Browser(Action::Location(format!("{server}/page"))),
    )
    .await;
    dispatch(&mut app, Message::Browser(Action::Go)).await;
    dispatch(&mut app, Message::Browser(Action::Scale(1.25))).await;
    let mut switched = false;
    let mut clicked = false;
    let mut fit_bounds = None;
    let mut preview_clicked = false;
    let harness = app.harness.clone().unwrap();
    let subscribe = || browser::subscription(&(Updates(harness.clone()), first.clone()));
    let mut observed = None;
    let mut frames = subscribe();
    dispatch(&mut app, frames.next().await.unwrap()).await;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
    loop {
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for native browser state"
        );
        let mut ui = UserInterface::build(app.view(), size, cache, &mut renderer);
        let mut layout = UiBounds::default();
        ui.operate(&renderer, &mut layout);
        let page = layout.browser_page.expect("active page");
        let mut messages = Vec::new();
        ui.update(
            &[iced::Event::Window(window::Event::RedrawRequested(
                iced::time::Instant::now(),
            ))],
            mouse::Cursor::Unavailable,
            &mut renderer,
            &mut iced::advanced::clipboard::Null,
            &mut messages,
        );
        renderer.reset(iced::Rectangle::with_size(size));
        ui.draw(
            &mut renderer,
            &theme::app(),
            &iced::advanced::renderer::Style {
                text_color: theme::default_colors().text,
            },
            mouse::Cursor::Unavailable,
        );
        let pixels = crate::test_renderer::screenshot(
            &mut renderer,
            Size::new(1200, 800),
            1.,
            iced::Color::BLACK,
        );
        let i = 4 * (page.center_y() as usize * 1200 + page.center_x() as usize);
        let pixel = &pixels[i..i + 3];
        let state = (pixel.to_vec(), page, switched, clicked, preview_clicked);
        if observed.as_ref() != Some(&state) {
            eprintln!(
                "browser panel: {state:?}, viewport {:?}",
                b.status(&first).viewport
            );
            observed = Some(state);
        }
        if pixel == [48, 201, 116] {
            assert!(clicked);
            if fit_bounds.is_none() {
                fit_bounds = Some(page);
                b.user(
                    &first,
                    radar_core::browser::UserCommand::Viewport {
                        fixed: Some((900, 1100)),
                    },
                )
                .unwrap();
            } else if b.status(&first).viewport.is_some()
                && !preview_clicked
                && page != fit_bounds.unwrap()
            {
                let fit = fit_bounds.unwrap();
                assert!(page.height < fit.height || page.width < fit.width);
                assert!((page.width / page.height - 900. / 1100.).abs() < 0.002);
                let target = iced::Point::new(
                    page.x + page.width * (0.65 + 40. / 900.),
                    page.y + page.height * (0.70 + 25. / 1100.),
                );
                let margin = if page.y > fit.y + 1. {
                    iced::Point::new(target.x, fit.y + 1.)
                } else {
                    iced::Point::new(fit.x + 1., target.y)
                };
                for (e, p) in [
                    (mouse::Event::ButtonPressed(mouse::Button::Left), target),
                    (mouse::Event::CursorMoved { position: margin }, margin),
                    (mouse::Event::ButtonReleased(mouse::Button::Left), margin),
                ] {
                    ui.update(
                        &[iced::Event::Mouse(e)],
                        mouse::Cursor::Available(p),
                        &mut renderer,
                        &mut iced::advanced::clipboard::Null,
                        &mut messages,
                    );
                }
                messages.extend(click_at(&mut ui, &mut renderer, target));
                preview_clicked = true;
            }
        }
        if pixel == [49, 66, 154] {
            assert!(preview_clicked);
            if b.status(&first).viewport.is_none() && Some(page) == fit_bounds {
                break;
            }
            if app.browser.menu.is_none() {
                messages.push(Message::Browser(Action::Menu(Some(browser::Menu::More))));
            } else if let Some((_, bounds)) =
                layout.labels.iter().find(|(s, _)| s == "Fit to panel")
            {
                messages.extend(click_at(&mut ui, &mut renderer, bounds.center()));
            }
        }
        let pink = pixel == [222, 49, 122];
        if switched && !clicked && pink {
            let target = iced::Point::new(page.x + page.width - 36., page.y + 27.);
            messages.extend(click_at(&mut ui, &mut renderer, target));
            ui.update(
                &[
                    iced::Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Right)),
                    iced::Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Right)),
                ],
                mouse::Cursor::Available(target),
                &mut renderer,
                &mut iced::advanced::clipboard::Null,
                &mut messages,
            );
            use keyboard::key::{Code, Named, Physical};
            for (key, code, modifiers, text) in [
                (
                    keyboard::Key::Named(Named::F9),
                    Code::F9,
                    keyboard::Modifiers::NONE,
                    None,
                ),
                (
                    keyboard::Key::Character("!".into()),
                    Code::Digit1,
                    keyboard::Modifiers::SHIFT,
                    Some("!"),
                ),
                (
                    keyboard::Key::Character(".".into()),
                    Code::Period,
                    keyboard::Modifiers::NONE,
                    Some("."),
                ),
            ] {
                ui.update(
                    &[
                        iced::Event::Keyboard(keyboard::Event::KeyPressed {
                            key: key.clone(),
                            modified_key: key.clone(),
                            physical_key: Physical::Code(code),
                            location: keyboard::Location::Standard,
                            modifiers,
                            text: text.map(Into::into),
                            repeat: false,
                        }),
                        iced::Event::Keyboard(keyboard::Event::KeyReleased {
                            key: key.clone(),
                            modified_key: key,
                            physical_key: Physical::Code(code),
                            location: keyboard::Location::Standard,
                            modifiers,
                        }),
                    ],
                    mouse::Cursor::Unavailable,
                    &mut renderer,
                    &mut iced::advanced::clipboard::Null,
                    &mut messages,
                );
            }
            clicked = true;
        }
        let dispatched = !messages.is_empty();
        cache = ui.into_cache();
        drive_ui_messages(
            App::view,
            &mut app,
            &mut renderer,
            &mut cache,
            size,
            messages,
        )
        .await;
        if pink && !switched {
            dispatch(&mut app, Message::Select(second.clone())).await;
            let mut other = UserInterface::build(app.view(), size, cache, &mut renderer);
            let mut m = vec![];
            other.update(
                &[iced::Event::Window(window::Event::RedrawRequested(
                    iced::time::Instant::now(),
                ))],
                mouse::Cursor::Unavailable,
                &mut renderer,
                &mut iced::advanced::clipboard::Null,
                &mut m,
            );
            cache = other.into_cache();
            drive_ui_messages(App::view, &mut app, &mut renderer, &mut cache, size, m).await;
            dispatch(&mut app, Message::Select(first.clone())).await;
            frames = subscribe();
            dispatch(&mut app, frames.next().await.unwrap()).await;
            switched = true;
            continue;
        }
        if dispatched {
            if let Some(Some(frame)) = frames.next().now_or_never() {
                dispatch(&mut app, frame).await;
            }
        } else {
            tokio::select! {
                frame = frames.next() => dispatch(&mut app, frame.unwrap()).await,
                changed = redraw.changed() => changed.unwrap(),
                () = tokio::time::sleep_until(deadline) => panic!("timed out waiting for native browser state"),
            }
        }
    }
    while !app.browser.ready_for_input() {
        dispatch(
            &mut app,
            tokio::time::timeout_at(deadline, frames.next())
                .await
                .expect("fit frame")
                .unwrap(),
        )
        .await;
    }
    let page = fit_bounds.unwrap();
    let input = iced::Point::new(page.x + page.width - 64., page.y + 27.);
    let link = iced::Point::new(page.x + 20., page.y + 88.);
    use text_menu::Action as Edit;
    let mut changes = b.subscribe();
    let mut wait = async |ready: fn(&radar_core::browser::Status) -> bool| {
        while !ready(&b.status(&first)) {
            tokio::time::timeout_at(deadline, changes.changed())
                .await
                .expect("page action")
                .unwrap();
        }
    };
    let mut cache = Cache::default();
    let mut click = async |app: &mut App, renderer: &mut iced::Renderer, point, button| {
        let messages = {
            let mut ui =
                UserInterface::build(app.view(), size, std::mem::take(&mut cache), renderer);
            let mut messages = vec![];
            ui.update(
                &[
                    iced::Event::Mouse(mouse::Event::ButtonPressed(button)),
                    iced::Event::Mouse(mouse::Event::ButtonReleased(button)),
                ],
                mouse::Cursor::Available(point),
                renderer,
                &mut iced::advanced::clipboard::Null,
                &mut messages,
            );
            cache = ui.into_cache();
            messages
        };
        drive_ui_messages(App::view, app, renderer, &mut cache, size, messages).await;
        while button == mouse::Button::Right && !app.text_menu_open() {
            dispatch(
                app,
                tokio::time::timeout_at(deadline, frames.next())
                    .await
                    .expect("context event")
                    .unwrap(),
            )
            .await;
        }
    };
    click(&mut app, &mut renderer, input, mouse::Button::Right).await;
    dispatch(&mut app, Message::TextAction(Edit::SelectAll)).await;
    wait(|s| s.selection.as_ref() == "!.").await;
    click(&mut app, &mut renderer, input, mouse::Button::Right).await;
    assert_eq!(
        copied_text(app.update(Message::TextAction(Edit::Cut))).await,
        "!."
    );
    wait(|s| s.title == "typed:").await;
    click(&mut app, &mut renderer, input, mouse::Button::Right).await;
    dispatch(
        &mut app,
        Message::TextAction(Edit::History(Direction::Undo)),
    )
    .await;
    wait(|s| s.title == "typed:!.").await;
    click(&mut app, &mut renderer, input, mouse::Button::Right).await;
    dispatch(
        &mut app,
        Message::TextAction(Edit::History(Direction::Redo)),
    )
    .await;
    wait(|s| s.title == "typed:").await;
    click(&mut app, &mut renderer, input, mouse::Button::Right).await;
    let paste = menu_paste(&mut app, "café").await;
    dispatch(&mut app, paste).await;
    wait(|s| s.title == "typed:café").await;
    click(&mut app, &mut renderer, input, mouse::Button::Right).await;
    use radar_core::browser::UserCommand as Cmd;
    let stale = menu_paste(&mut app, "expired").await;
    b.user(
        &first,
        Cmd::Move {
            x: 20,
            y: 150,
            mods: 0,
            leave: false,
        },
    )
    .unwrap();
    wait(|s| s.title == "moved" && s.context.is_none()).await;
    dispatch(&mut app, stale).await;
    for text in ["first", "β"] {
        b.paste(&first, move || Some(text.into())).unwrap();
    }
    b.user(&first, Cmd::Text { text: "!".into() }).unwrap();
    wait(|s| s.title == "other:firstβ!").await;
    click(&mut app, &mut renderer, link, mouse::Button::Right).await;
    assert_eq!(
        copied_text(app.update(Message::TextAction(Edit::CopyLink))).await,
        format!("{server}/other")
    );
    click(&mut app, &mut renderer, link, mouse::Button::Left).await;
    wait(|s| s.selection.as_ref() == "Linked text").await;
    let shortcut = {
        let mut ui = UserInterface::build(app.view(), size, Cache::default(), &mut renderer);
        let mut messages = vec![];
        let key = keyboard::Key::Character("c".into());
        ui.update(
            &[iced::Event::Keyboard(keyboard::Event::KeyPressed {
                key: key.clone(),
                modified_key: key,
                physical_key: keyboard::key::Physical::Code(keyboard::key::Code::KeyC),
                location: keyboard::Location::Standard,
                modifiers: keyboard::Modifiers::CTRL,
                text: None,
                repeat: false,
            })],
            mouse::Cursor::Unavailable,
            &mut renderer,
            &mut iced::advanced::clipboard::Null,
            &mut messages,
        );
        let [copy] = messages.try_into().expect("copy shortcut");
        copy
    };
    let copied = copied_text(app.update(shortcut)).await;
    assert_eq!(copied, "Linked text");
    click(&mut app, &mut renderer, link, mouse::Button::Right).await;
    assert_eq!(
        copied_text(app.update(Message::TextAction(Edit::Copy))).await,
        copied
    );
    click(&mut app, &mut renderer, link, mouse::Button::Right).await;
    drive_ui_messages(
        App::view,
        &mut app,
        &mut renderer,
        &mut Cache::default(),
        size,
        vec![Message::TextAction(Edit::Quote)],
    )
    .await;
    assert!(!app.browser.page_focused());
    assert_eq!(app.editor.text(), "> Linked text\n\n");
    click(&mut app, &mut renderer, link, mouse::Button::Right).await;
    drive_ui_messages(
        App::view,
        &mut app,
        &mut renderer,
        &mut Cache::default(),
        size,
        vec![Message::TextAction(Edit::Find)],
    )
    .await;
    assert!(!app.browser.page_focused());
    assert_eq!(app.browser.find.as_deref(), Some("Linked text"));
    click(&mut app, &mut renderer, link, mouse::Button::Right).await;
    dispatch(&mut app, Message::TextAction(Edit::OpenLink)).await;
    wait(|s| s.url.ends_with("/other") && !s.loading).await;
    dispatch(&mut app, Message::ToggleAgents).await;
    assert!(app.right_panel == Some(RightPanel::Agents));
    b.shutdown().unwrap();
    http.abort();
}

#[tokio::test]
#[ignore = "requires packaged CEF; run just browser-smoke"]
async fn native_browser_toolbar_preserves_page_until_close() {
    let mut app = app();
    let project = app.smoke_dir.clone().unwrap();
    stored_session(&mut app, project).await;
    let id = app.selected.clone().unwrap();
    let browser = app.harness.as_ref().unwrap().browser.clone();
    let size = Size::new(1600., 720.);
    app.window_width = size.width;
    app.catalog.settings.settings_width = 600.;
    dispatch(&mut app, Message::Browser(Action::Toggle)).await;
    let tab = browser.status(&id).surface_id.unwrap();
    let mut renderer = header_renderer();
    let mut cache = Cache::default();
    let mut probe = |app: &App, point: Option<iced::Point>| {
        let mut ui =
            UserInterface::build(app.view(), size, std::mem::take(&mut cache), &mut renderer);
        let mut bounds = UiBounds::default();
        ui.operate(&renderer, &mut bounds);
        let messages = point
            .map(|p| click_at(&mut ui, &mut renderer, p))
            .unwrap_or_default();
        cache = ui.into_cache();
        (bounds, messages)
    };
    let wide = probe(&app, None).0;
    let address = wide.browser_field.unwrap();
    let wide_page = wide.browser_page.unwrap();
    dispatch(
        &mut app,
        Message::Browser(Action::Menu(Some(browser::Menu::Driver))),
    )
    .await;
    let handoff = probe(&app, None).0;
    assert_eq!(wide.browser_page, handoff.browser_page);
    dispatch(&mut app, Message::Browser(Action::Control)).await;
    assert!(browser.status(&id).user_control);

    probe(&app, Some(address.center()));
    app.catalog.settings.settings_width = 260.;
    let narrow = probe(&app, None).0;
    assert_eq!(
        narrow.focused,
        Some(iced::advanced::widget::Id::new("browser-location"))
    );
    let field = narrow.browser_field.unwrap();
    let page = narrow.browser_page.unwrap();
    assert!((page.y - wide_page.y).abs() < 1.);
    assert!(field.width > 0. && field.width < address.width);
    dispatch(
        &mut app,
        Message::Browser(Action::Menu(Some(browser::Menu::More))),
    )
    .await;
    let menu = probe(&app, None).0;
    assert_eq!(Some(page), menu.browser_page);
    dispatch(&mut app, Message::Browser(Action::FindFocus)).await;
    assert!(app.browser.find_open());
    let find = probe(&app, None).0;
    assert_eq!(find.browser_page, Some(page));
    assert!((find.browser_field.unwrap().center_y() - field.center_y()).abs() < 1.);
    tokio::time::timeout(Duration::from_secs(30), async {
        let mut changes = browser.subscribe();
        while browser.frame(&id, None).unwrap().is_none() {
            changes.changed().await.unwrap();
        }
    })
    .await
    .expect("timed out waiting for initial browser frame");
    refresh_frame(&mut app).await;
    for m in probe(&app, Some(page.center())).1 {
        dispatch(&mut app, m).await;
    }
    assert!(app.browser.page_focused());
    let Message::Event(escape) = footer_key(keyboard::key::Named::Escape) else {
        unreachable!()
    };
    let mut renderer = header_renderer();
    let mut ui = UserInterface::build(app.view(), size, Cache::default(), &mut renderer);
    let mut keys = Vec::new();
    ui.update(
        &[escape],
        mouse::Cursor::Unavailable,
        &mut renderer,
        &mut iced::advanced::clipboard::Null,
        &mut keys,
    );
    drop(ui);
    assert!(matches!(
        keys.as_slice(),
        [Message::Browser(Action::EndFind)]
    ));
    for m in keys {
        dispatch(&mut app, m).await;
    }
    assert!(!app.browser.find_open());
    dispatch(&mut app, Message::Browser(Action::Toggle)).await;
    assert!(app.right_panel != Some(RightPanel::Browser));
    assert_eq!(browser.status(&id).surface_id, Some(tab));
    dispatch(&mut app, Message::Browser(Action::Toggle)).await;
    dispatch(&mut app, Message::Browser(Action::Close)).await;
    assert!(
        app.right_panel != Some(RightPanel::Browser) && browser.status(&id).surface_id.is_none()
    );
    browser.shutdown().unwrap();
}
