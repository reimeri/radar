use super::*;

async fn open_image(app: &mut App, open: Message) {
    let ready =
        crate::test_renderer::upload(&crate::test_renderer::new(16.), app.update(open)).await;
    assert!(matches!(
        ready,
        Message::Image(crate::image_view::Message::Frame(_, Ok(_)))
    ));
    let _next = app.update(ready);
}

#[tokio::test]
async fn user_gallery_loads_overflow_on_demand_and_keeps_it_clickable_in_narrow_messages() {
    use iced::advanced::{layout, widget::Tree};
    use iced::futures::StreamExt;
    use radar_core::chat_attachment::ChatAttachment;

    let mut app = app();
    let root = app.smoke_dir.clone().unwrap();
    let store = radar_core::media::MediaStore::new(root.join("images"));
    let first = store
        .image(include_bytes!("../../fixtures/media.png"))
        .unwrap();
    let last = store
        .image(include_bytes!("../../fixtures/media.gif"))
        .unwrap();
    let mut attachments = vec![ChatAttachment::Image(first); 17];
    attachments.push(ChatAttachment::Image(last.clone()));
    let mut session = Session::new(root, &app.catalog.settings);
    for text in ["", "Notes"] {
        session.accept(UserMessage {
            text: text.into(),
            attachments: attachments.clone(),
            ..Default::default()
        });
    }
    app.current_session = Some(snapshot(session));
    app.rebuild_transcript();
    app.prepare_visible();
    let initial = Task::batch(app.tasks.drain(..));
    drain(&mut app, initial).await;

    let renderer = header_renderer();
    let bottom_right = |app: &App, i: usize, width: f32| {
        let mut entry = app.entry_view(&app.current().unwrap().entries[i], i);
        let mut tree = Tree::new(entry.as_widget());
        let size = entry
            .as_widget_mut()
            .layout(
                &mut tree,
                &renderer,
                &layout::Limits::new(Size::ZERO, Size::new(width, f32::INFINITY)),
            )
            .size();
        iced::Point::new(size.width - 30., size.height - 30.)
    };
    let activate = |app: &App, i: usize, width: f32, point| {
        let entry = app.entry_view(&app.current().unwrap().entries[i], i);
        crate::image_transition::tests::activate(container(entry).max_width(width).into(), point)
    };
    let narrow = bottom_right(&app, 1, 90.);
    assert!(matches!(
        activate(&app, 1, 90., narrow),
        Message::ToggleGallery(_)
    ));
    let grid = bottom_right(&app, 0, 800.);
    let expand = activate(&app, 0, 800., grid);
    assert!(matches!(expand, Message::ToggleGallery(_)));
    let mut work =
        iced_runtime::task::into_stream(app.update(expand.clone())).expect("load remaining images");
    let mut loaded_last = false;
    while let Some(action) = work.next().await {
        if let iced_runtime::Action::Output(message) = action {
            if let Message::Image(crate::image_view::Message::Thumbnail(path, Some(Ok(_)))) =
                &message
            {
                loaded_last |= Some(path) == last.thumbnail.as_ref();
            }
            dispatch(&mut app, message).await;
        }
    }
    assert!(loaded_last);
    assert!(bottom_right(&app, 0, 800.).y > grid.y);
    assert!(matches!(
        activate(&app, 0, 800., grid),
        Message::OpenImage(ImageTarget::Saved(_), Some(_))
    ));
    dispatch(&mut app, expand).await;
    assert!(matches!(
        activate(&app, 0, 800., grid),
        Message::ToggleGallery(_)
    ));
}

#[tokio::test]
async fn image_settings_credentials_and_modal_survive_real_ui_updates() {
    let mut app = app();
    dispatch(&mut app, Message::ToggleSettings).await;
    dispatch(&mut app, Message::SettingsTab(SettingsTab::Images)).await;
    let store = app.harness.as_ref().unwrap().store.clone();
    dispatch(&mut app, Message::ImageModel("custom-image-model".into())).await;
    dispatch(&mut app, Message::ImageModel("invalid id".into())).await;
    dispatch(
        &mut app,
        Message::ImageBackend(radar_core::image_tools::Backend::Api),
    )
    .await;
    dispatch(&mut app, Message::ImageQuality("high".into())).await;
    dispatch(&mut app, Message::CloseRightPanel).await;
    let saved = store.load().unwrap().0.settings.images;
    assert_eq!(saved.model, "custom-image-model");
    assert_eq!(saved.quality, "high");
    assert_eq!(saved.backend, radar_core::image_tools::Backend::Api);
    dispatch(&mut app, Message::ToggleSettings).await;
    dispatch(&mut app, Message::ResetImageModel).await;
    let reset = store.load().unwrap().0.settings.images;
    assert_eq!(reset.model, radar_core::image_tools::DEFAULT_API_MODEL);
    assert_eq!(reset.backend, saved.backend);
    assert_eq!(reset.quality, saved.quality);
    dispatch(&mut app, Message::ApiKey("private-test-key".into())).await;
    dispatch(&mut app, Message::SaveApiKey).await;
    assert!(app.api_key_configured);
    assert!(app.api_key_draft.is_empty());
    assert_eq!(
        app.harness
            .as_ref()
            .unwrap()
            .store
            .api_key()
            .unwrap()
            .as_deref(),
        Some("private-test-key")
    );
    dispatch(&mut app, Message::RemoveApiKey).await;
    assert!(!app.api_key_configured);
    let root = app.smoke_dir.as_ref().unwrap().clone();
    let media = radar_core::media::MediaStore::new(root.join("test-media"))
        .image(include_bytes!("../../fixtures/media.gif"))
        .unwrap();
    stored_session(&mut app, root).await;
    let id = app.selected.clone().unwrap();
    let entry_id = radar_core::store::id();
    let h = app.harness.as_ref().unwrap().clone();
    h.edit(&id, |s| {
        s.entries.push(Entry {
            id: entry_id.clone(),
            text: String::new(),
            kind: EntryKind::Tool {
                name: "image_gen__imagegen".into(),
                input: "generate".into(),
                output: media.description(),
                complete: true,
                failed: false,
                command_status: None,
                cell_id: None,
                parent: None,
                media: vec![media.clone()],
                web: None,
            },
        })
    })
    .unwrap();
    dispatch(&mut app, Message::Changed).await;
    dispatch(&mut app, Message::ToggleEntry(entry_id)).await;
    let open = crate::image_transition::tests::activate(
        app.image_view.thumbnail(&media),
        iced::Point::new(media.width as f32 / 2., media.height as f32 / 2.),
    );
    open_image(&mut app, open).await;
    assert!(matches!(&app.modal,Some(Modal::Image(m)) if m==&media));
    let settle = || {
        Message::Image(crate::image_view::Message::Tick(
            std::time::Instant::now() + Duration::from_secs(2),
        ))
    };
    dispatch(&mut app, settle()).await;
    dispatch(&mut app, Message::Dismiss).await;
    assert!(matches!(app.modal, Some(Modal::Image(_))));
    dispatch(&mut app, settle()).await;
    assert!(app.modal.is_none());
    let reloaded = h.store.load_session(&id).unwrap();
    assert!(matches!(&reloaded.entries[0].kind,EntryKind::Tool {media:m,..} if m==&vec![media]));
}
#[tokio::test]
async fn markdown_images_load_in_chat_open_modal_and_retry_after_source_disappears() {
    let mut app = app();
    let root = app.smoke_dir.clone().unwrap();
    std::fs::write(
        root.join("chat.gif"),
        include_bytes!("../../fixtures/media.gif"),
    )
    .unwrap();
    let svg = br#"<?xml version="1.0"?>
        <svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 237 912">
            <circle cx="23" cy="40" r="13"/>
        </svg>"#;
    std::fs::write(root.join("diagram.svg"), svg).unwrap();
    stored_session(&mut app, root.clone()).await;
    let id = app.selected.clone().unwrap();
    let h = app.harness.as_ref().unwrap().clone();
    let reply = "Before\n\n![Caption](chat.gif)\n\n![Diagram](diagram.svg)\n\nAfter";
    h.edit(&id, |s| {
        s.entries.push(Entry {
            id: "markdown-image".into(),
            text: reply.into(),
            kind: EntryKind::Reply { final_at: None },
        })
    })
    .unwrap();
    dispatch(&mut app, Message::Changed).await;
    let loaded = app
        .markdown_images
        .loaded("chat.gif")
        .expect("visible image decoded");
    assert_eq!((loaded.width, loaded.height), (96, 64));
    open_image(
        &mut app,
        Message::OpenImage(ImageTarget::Markdown("chat.gif".into()), None),
    )
    .await;
    let Some(Modal::MarkdownImage(image)) = &app.modal else {
        panic!("image modal must open")
    };
    assert_eq!((image.width, image.height), (loaded.width, loaded.height));
    assert_eq!(image.bytes, loaded.bytes);
    dispatch(&mut app, Message::Dismiss).await;
    assert!(app.modal.is_none());
    let diagram = app.markdown_images.loaded("diagram.svg").unwrap();
    assert_eq!((diagram.width, diagram.height), (237, 912));
    assert_eq!(diagram.bytes.as_slice(), svg);
    std::fs::remove_file(root.join("diagram.svg")).unwrap();
    open_image(
        &mut app,
        Message::OpenImage(ImageTarget::Markdown("diagram.svg".into()), None),
    )
    .await;
    dispatch(&mut app, Message::Dismiss).await;
    std::fs::remove_file(root.join("chat.gif")).unwrap();
    stored_session(&mut app, root.clone()).await;
    assert!(app.markdown_images.loaded("chat.gif").is_none());
    dispatch(&mut app, Message::Select(id.clone())).await;
    assert!(
        app.markdown_images.loaded("chat.gif").is_none(),
        "reopening must read the source, not a saved copy"
    );
    std::fs::write(
        root.join("chat.gif"),
        include_bytes!("../../fixtures/media.gif"),
    )
    .unwrap();
    dispatch(&mut app, Message::RetryMarkdownImage("chat.gif".into())).await;
    assert!(app.markdown_images.loaded("chat.gif").is_some());
    let saved = h.store.load_session(&id).unwrap();
    assert_eq!(saved.entries[0].text, reply);
    assert!(matches!(saved.entries[0].kind, EntryKind::Reply { .. }));
}

#[tokio::test]
async fn relinking_a_replaced_image_refreshes_the_shared_chat_preview() {
    let mut app = app();
    let root = app.smoke_dir.clone().unwrap();
    let path = root.join("plot.png");
    let original = include_bytes!("../../fixtures/media.png");
    let replacement = include_bytes!("../../fixtures/large-transparent.png");
    stored_session(&mut app, root).await;
    let session = app.selected.clone().unwrap();
    let harness = app.harness.as_ref().unwrap().clone();
    for (id, bytes) in [
        ("first", original.as_slice()),
        ("second", replacement.as_slice()),
    ] {
        std::fs::write(&path, bytes).unwrap();
        harness
            .edit(&session, |s| {
                s.entries.push(Entry {
                    id: id.into(),
                    text: format!("![{id} plot](plot.png)"),
                    kind: EntryKind::Reply { final_at: None },
                });
            })
            .unwrap();
        dispatch(&mut app, Message::Changed).await;
        let preview = app.markdown_images.loaded("plot.png").unwrap();
        assert_eq!(preview.bytes.as_slice(), bytes);
    }
    dispatch(
        &mut app,
        Message::OpenImage(ImageTarget::Markdown("plot.png".into()), None),
    )
    .await;
    let Some(Modal::MarkdownImage(image)) = &app.modal else {
        panic!("the shared preview must open")
    };
    assert_eq!(image.bytes.as_slice(), replacement);
}
