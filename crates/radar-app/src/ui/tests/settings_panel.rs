use super::*;
use radar_core::models::{ASTRA, LUNA};

#[tokio::test]
async fn theme_picker_hit_testing_clears_the_preview_between_groups() {
    let app = app();
    let size = Size::new(360., 960.);
    let mut renderer = header_renderer();
    let mut cache = iced_runtime::user_interface::Cache::new();
    let mut preview = None;
    let mut previous = None;
    for y in (0..size.height as u32).step_by(10) {
        let position = iced::Point::new(size.width / 2., y as f32);
        let mut ui = iced_runtime::UserInterface::build(
            pointer_input(app.theme_picker(preview), true, Default::default()),
            size,
            cache,
            &mut renderer,
        );
        let mut messages = Vec::new();
        ui.update(
            &[iced::Event::Mouse(mouse::Event::CursorMoved { position })],
            mouse::Cursor::Available(position),
            &mut renderer,
            &mut iced::advanced::clipboard::Null,
            &mut messages,
        );
        cache = ui.into_cache();
        for message in messages {
            if let Message::PreviewTheme(next) = message {
                if let Some(index) = next {
                    let dark = theme::PRESETS[index].theme.extended_palette().is_dark;
                    if previous == Some(true) && !dark {
                        assert!(preview.is_none());
                        return;
                    }
                    previous = Some(dark);
                }
                preview = next;
            }
        }
    }
    panic!("expected to reach the light section after the dark section");
}

#[tokio::test]
async fn theme_previews_are_transient_until_confirmed() {
    use iced::{keyboard::key::Named, theme::Base};

    let mut app = app();
    let store = app.harness.as_ref().unwrap().store.clone();
    let original = app.theme();
    let other = theme::PRESETS
        .iter()
        .position(|p| p.theme.extended_palette().is_dark != original.extended_palette().is_dark)
        .unwrap();
    dispatch(&mut app, Message::ToggleSettings).await;
    dispatch(&mut app, Message::SettingsTab(SettingsTab::General)).await;
    dispatch(&mut app, Message::ShowThemes).await;
    dispatch(&mut app, Message::PreviewTheme(Some(other))).await;
    assert_eq!(app.theme(), theme::PRESETS[other].theme);
    dispatch(&mut app, Message::Font(19.)).await;
    assert_eq!(store.load().unwrap().0.settings.theme, original.name());
    dispatch(&mut app, Message::PreviewTheme(None)).await;
    assert_eq!(app.theme(), original);

    dispatch(&mut app, footer_key(Named::ArrowDown)).await;
    let preview = app.theme();
    assert_ne!(preview, original);
    dispatch(&mut app, footer_key(Named::Escape)).await;
    assert_eq!(app.theme(), original);
    assert!(app.right_panel == Some(RightPanel::Settings));

    dispatch(&mut app, Message::ShowThemes).await;
    dispatch(&mut app, footer_key(Named::ArrowDown)).await;
    dispatch(&mut app, footer_key(Named::Enter)).await;
    dispatch(&mut app, Message::CancelSettings).await;
    assert_eq!(app.theme(), preview);
    assert_eq!(store.load().unwrap().0.settings.theme, preview.name());
}

#[tokio::test]
async fn dismissing_settings_discards_drafts_but_keeps_saved_values() {
    for (dismiss, saved_fast) in [
        (Message::CancelSettings, false),
        (Message::ToggleAgents, true),
    ] {
        let mut app = app();
        let model = ASTRA.family;
        dispatch(&mut app, Message::ToggleSettings).await;
        dispatch(&mut app, Message::ModelFast(model.into(), saved_fast)).await;
        dispatch(&mut app, Message::ModelContext(ASTRA.id, "128000".into())).await;
        dispatch(&mut app, Message::Threshold("75".into())).await;
        dispatch(&mut app, Message::ApplySettings).await;
        assert!(app.right_panel != Some(RightPanel::Settings));

        dispatch(&mut app, Message::ToggleSettings).await;
        dispatch(&mut app, Message::ModelFast(model.into(), !saved_fast)).await;
        dispatch(&mut app, Message::ModelContext(ASTRA.id, "invalid".into())).await;
        dispatch(&mut app, Message::Threshold("42".into())).await;
        dispatch(&mut app, Message::ApiKey("unsaved-key".into())).await;
        let predictions = !app.catalog.settings.predict_next_message;
        dispatch(&mut app, Message::PredictionsEnabled(predictions)).await;
        dispatch(&mut app, Message::Font(19.)).await;
        assert_eq!(app.catalog.settings.models[model].fast, saved_fast);

        dispatch(&mut app, dismiss).await;
        assert!(app.right_panel != Some(RightPanel::Settings));
        assert!(app.api_key_draft.is_empty());
        dispatch(&mut app, Message::ToggleSettings).await;
        assert!(app.right_panel == Some(RightPanel::Settings));
        assert_eq!(app.settings.models[model].fast, saved_fast);
        assert_eq!(app.context_limits[ASTRA.id], "128000");
        assert_eq!(app.threshold_text, "75");
        assert_eq!(app.settings.font_size, 19.);
        let saved = app.harness.as_ref().unwrap().store.load().unwrap().0;
        assert_eq!(saved.settings.models[model].fast, saved_fast);
        assert_eq!(saved.settings.predict_next_message, predictions);
        assert_eq!(saved.settings.font_size, 19.);
    }
}

#[tokio::test]
async fn save_closes_settings_only_after_success_and_autosave_keeps_it_open() {
    let mut app = app();
    app.right_panel = Some(RightPanel::Settings);
    dispatch(&mut app, Message::Font(17.)).await;
    assert!(app.right_panel == Some(RightPanel::Settings));
    dispatch(&mut app, Message::ModelContext(LUNA.id, "240000".into())).await;
    for invalid in ["invalid", "0"] {
        dispatch(&mut app, Message::ModelContext(ASTRA.id, invalid.into())).await;
        dispatch(&mut app, Message::SettingsTab(SettingsTab::Images)).await;
        dispatch(&mut app, Message::ApplySettings).await;
        assert!(app.right_panel == Some(RightPanel::Settings));
        assert_eq!(app.settings_tab, SettingsTab::Models);
        assert!(app.show_settings_errors);
        assert!(app.error.is_none());
    }
    dispatch(&mut app, Message::ModelContext(ASTRA.id, "128000".into())).await;
    dispatch(&mut app, Message::Threshold("120".into())).await;
    dispatch(&mut app, Message::ApplySettings).await;
    assert_eq!(app.settings_tab, SettingsTab::General);
    assert!(app.error.is_none());
    dispatch(&mut app, Message::Threshold("75".into())).await;
    let save = app.update(Message::ApplySettings);
    assert!(
        app.right_panel == Some(RightPanel::Settings),
        "wait for persistence before closing"
    );
    drain(&mut app, save).await;
    assert!(app.right_panel != Some(RightPanel::Settings));
    assert!(app.error.is_none());
    let h = app.harness.as_ref().unwrap().clone();
    let saved = h.store.load().unwrap().0.settings;
    assert_eq!(saved.compact_percent, 75);
    assert_eq!(saved.context_limit(ASTRA.id), 128_000);
    assert_eq!(saved.context_limit(LUNA.id), 240_000);

    dispatch(&mut app, Message::ToggleSettings).await;
    assert!(!app.show_settings_errors);
    dispatch(&mut app, Message::ModelContext(ASTRA.id, String::new())).await;
    dispatch(&mut app, Message::ApplySettings).await;
    let saved = h.store.load().unwrap().0.settings;
    assert_eq!(saved.context_limit(ASTRA.id), ASTRA.context_limit);
    assert_eq!(saved.context_limit(LUNA.id), 240_000);
}

#[tokio::test]
async fn successful_settings_save_does_not_close_an_untouched_reopened_panel() {
    let mut app = app();
    dispatch(&mut app, Message::ToggleSettings).await;
    dispatch(&mut app, Message::Threshold("65".into())).await;
    let apply = app.update(Message::ApplySettings);
    dispatch(&mut app, Message::CancelSettings).await;
    dispatch(&mut app, Message::ToggleSettings).await;
    drain(&mut app, apply).await;
    assert!(app.right_panel == Some(RightPanel::Settings));
    assert_eq!(app.threshold_text, "65");
    assert_eq!(app.catalog.settings.compact_percent, 65);
}

#[tokio::test]
async fn subagent_edits_are_staged_and_saved_independently() {
    let mut app = app();
    let review = Profile::Review;
    let luna_effort = LUNA
        .efforts
        .iter()
        .copied()
        .find(|e| !ASTRA.efforts.contains(e))
        .unwrap_or(LUNA.efforts[0]);
    let astra_effort = *ASTRA.efforts.last().unwrap();
    dispatch(&mut app, Message::ToggleSettings).await;
    dispatch(&mut app, Message::SubagentModel(review, LUNA)).await;
    dispatch(
        &mut app,
        Message::SubagentEffort(review, luna_effort.into()),
    )
    .await;
    dispatch(&mut app, Message::SubagentFast(review, true)).await;
    dispatch(&mut app, Message::SubagentModel(review, ASTRA)).await;
    assert!(
        ASTRA
            .efforts
            .contains(&app.settings.subagents[&review].effort.as_str())
    );
    dispatch(
        &mut app,
        Message::SubagentEffort(review, astra_effort.into()),
    )
    .await;
    assert_eq!(app.catalog.settings.subagents[&review], review.defaults());
    dispatch(&mut app, Message::ApplySettings).await;
    let saved = app
        .harness
        .as_ref()
        .unwrap()
        .store
        .load()
        .unwrap()
        .0
        .settings;
    let config = &saved.subagents[&review];
    assert_eq!(
        (config.model.as_str(), config.effort.as_str(), config.fast),
        (ASTRA.id, astra_effort, true)
    );
    assert_eq!(
        saved.subagents[&Profile::Explore],
        Profile::Explore.defaults()
    );
    assert_eq!(saved.models, Settings::default().models);
}

#[tokio::test]
async fn session_overrides_survive_reselection_without_changing_model_defaults() {
    let mut app = app();
    let h = app.harness.as_ref().unwrap().clone();
    let luna_effort = LUNA.efforts[LUNA.efforts.len() / 2];
    let astra_effort = PERSISTENT;
    let next_effort = LUNA
        .efforts
        .iter()
        .copied()
        .find(|&e| e != luna_effort)
        .unwrap();
    dispatch(
        &mut app,
        Message::ModelEffort(LUNA.family.into(), luna_effort.into()),
    )
    .await;
    dispatch(&mut app, Message::ModelFast(LUNA.family.into(), false)).await;
    dispatch(
        &mut app,
        Message::ModelEffort(ASTRA.family.into(), astra_effort.into()),
    )
    .await;
    dispatch(&mut app, Message::ModelFast(ASTRA.family.into(), true)).await;
    dispatch(&mut app, Message::Model(ASTRA.id.into())).await;
    dispatch(&mut app, Message::ApplySettings).await;
    let (catalog, _, _) = h.store.load().unwrap();
    assert_eq!(catalog.settings.model, ASTRA.id);
    assert_eq!(catalog.settings.models[ASTRA.family].effort, astra_effort);
    assert!(catalog.settings.models[ASTRA.family].fast);

    dispatch(&mut app, Message::Create(PathBuf::from("/models"))).await;
    assert_eq!(app.current().unwrap().effort, astra_effort);
    assert!(app.current().unwrap().fast);
    dispatch(&mut app, Message::SessionModel(LUNA.id.into())).await;
    assert_eq!(app.current().unwrap().effort, luna_effort);
    assert!(!app.current().unwrap().fast);
    dispatch(&mut app, Message::SessionFast(true)).await;
    assert!(app.current().unwrap().fast);
    assert_eq!(app.current().unwrap().effort, luna_effort);

    stored_session(&mut app, PathBuf::from("/models")).await;
    let id = app.selected.clone().unwrap();
    dispatch(&mut app, Message::SessionModel(LUNA.id.into())).await;
    dispatch(&mut app, Message::SessionEffort(next_effort.into())).await;
    dispatch(&mut app, Message::SessionFast(true)).await;
    dispatch(&mut app, Message::SessionModel(LUNA.id.into())).await;
    let saved = h.store.load_session(&id).unwrap();
    assert_eq!(saved.model, LUNA.id);
    assert_eq!(saved.effort, next_effort);
    assert!(saved.fast);
    dispatch(&mut app, Message::New).await;
    dispatch(&mut app, Message::Select(id)).await;
    assert_eq!(app.current().unwrap().model, LUNA.id);
    assert_eq!(app.current().unwrap().effort, next_effort);
    assert!(app.current().unwrap().fast);
    assert_eq!(app.catalog.settings.models[LUNA.family].effort, luna_effort);
    assert!(!app.catalog.settings.models[LUNA.family].fast);
}

#[tokio::test]
async fn account_limits_refresh_and_do_not_cross_logins() {
    use radar_core::auth::limits::Window;
    let mut app = app();
    dispatch(&mut app, Message::Account(Some("first".into()))).await;
    let generation = app.account_generation;
    dispatch(
        &mut app,
        Message::AccountLimits(generation, Err("offline".into())),
    )
    .await;
    dispatch(
        &mut app,
        Message::ResetCredits(generation, Err("offline".into())),
    )
    .await;
    dispatch(&mut app, Message::ToggleUsageDetails).await;
    dispatch(&mut app, credits(generation, &[])).await;
    assert!(app.show_usage_details);
    let limits = AccountLimits {
        plan_type: Some("pro".into()),
        five_hour: None,
        weekly: Some(Window {
            remaining: 63,
            resets_at: Some(radar_core::store::now() + 3 * 3600),
        }),
    };
    dispatch(
        &mut app,
        Message::AccountLimits(generation, Ok(limits.clone())),
    )
    .await;
    assert!(matches!(&app.account_limits, Some(Ok(current)) if current == &limits));
    assert!(!app.show_usage_details);
    let refreshed = AccountLimits {
        weekly: None,
        ..limits.clone()
    };
    dispatch(
        &mut app,
        Message::AccountLimits(generation, Ok(refreshed.clone())),
    )
    .await;
    assert!(matches!(&app.account_limits, Some(Ok(current)) if current == &refreshed));

    dispatch(&mut app, Message::Account(None)).await;
    dispatch(&mut app, Message::Account(Some("second".into()))).await;
    assert_ne!(app.account_generation, generation);
    dispatch(&mut app, Message::AccountLimits(generation, Ok(limits))).await;
    assert!(app.account_limits.is_none());
}

fn credits(generation: u64, entries: &[(&str, &str)]) -> Message {
    let data: Vec<_> = entries
        .iter()
        .map(|(id, status)| serde_json::json!({ "id": id, "status": status }))
        .collect();
    let list = serde_json::from_value(serde_json::json!({ "credits": data })).unwrap();
    Message::ResetCredits(generation, Ok(list))
}

fn usage(generation: u64, five_hour: u8, weekly: u8) -> Message {
    use radar_core::auth::limits::Window;
    let now = radar_core::store::now();
    let window = |remaining, at| {
        Some(Window {
            remaining,
            resets_at: Some(at),
        })
    };
    let limits = AccountLimits {
        five_hour: window(five_hour, now - 60),
        weekly: window(weekly, now + 3600),
        ..Default::default()
    };
    Message::AccountLimits(generation, Ok(limits))
}

async fn start_reset() -> (App, Message) {
    let mut app = app();
    dispatch(&mut app, Message::Account(Some("first".into()))).await;
    dispatch(&mut app, Message::ToggleSettings).await;
    let generation = app.account_generation;
    dispatch(&mut app, usage(generation, 5, 26)).await;
    let poll = credits(
        generation,
        &[("first", "available"), ("second", "available")],
    );
    dispatch(&mut app, poll.clone()).await;
    dispatch(&mut app, Message::UseReset(generation, "second".into())).await;
    assert!(matches!(&app.modal, Some(Modal::UseReset(id)) if id == "second"));
    drop(app.update(Message::Confirm));
    assert!(matches!(&app.resets.state, ResetState::Applying(c, _) if c.id == "second"));
    (app, poll)
}

#[tokio::test]
async fn selected_reset_credit_cannot_return_from_an_old_poll() {
    let (mut app, poll) = start_reset().await;
    let generation = app.account_generation;
    dispatch(
        &mut app,
        Message::ResetUsed(generation, Ok(ResetOutcome::Reset)),
    )
    .await;
    assert!(matches!(
        app.resets.state,
        ResetState::Reported(ResetOutcome::Reset)
    ));
    dispatch(&mut app, poll.clone()).await;
    assert!(app.resets.list.is_none());

    dispatch(&mut app, Message::Account(Some("second account".into()))).await;
    dispatch(&mut app, poll).await;
    assert!(app.resets.list.is_none());
    assert!(matches!(app.resets.state, ResetState::Idle));
}

fn status(app: &App) -> ResetCheck {
    let ResetState::Unconfirmed(check) = &app.resets.state else {
        panic!("expected reset check")
    };
    check.status
}

#[tokio::test]
async fn reset_confirmation_requires_fresh_evidence_for_the_selected_credit() {
    let (mut app, _) = start_reset().await;
    let old = app.account_generation;
    dispatch(&mut app, Message::ResetUsed(old, Err("503".into()))).await;
    let generation = app.account_generation;
    let missing = credits(generation, &[("first", "redeemed")]);
    dispatch(&mut app, missing).await;
    dispatch(&mut app, usage(old, 100, 100)).await;
    dispatch(&mut app, usage(generation, 100, 26)).await;
    assert!(app.resets.busy());
    dispatch(&mut app, Message::ResetCheckElapsed(generation)).await;
    assert_eq!(status(&app), ResetCheck::NoLongerAvailable);

    dispatch(&mut app, Message::CheckReset(generation)).await;
    let retry = app.account_generation;
    let selected = |status| credits(retry, &[("second", status)]);
    dispatch(&mut app, usage(retry, 100, 99)).await;
    dispatch(&mut app, Message::ResetCheckElapsed(generation)).await;
    dispatch(&mut app, selected("available")).await;
    dispatch(&mut app, Message::UseReset(retry, "second".into())).await;
    assert!(app.modal.is_none());
    assert!(app.resets.busy());
    dispatch(&mut app, credits(retry, &[])).await;
    assert_eq!(status(&app), ResetCheck::LikelyApplied);
    dispatch(
        &mut app,
        Message::ResetCredits(retry, Err("offline".into())),
    )
    .await;
    assert_eq!(status(&app), ResetCheck::LikelyApplied);
}

#[tokio::test(start_paused = true)]
async fn unanswered_reset_times_out_even_after_leaving_settings() {
    use iced::futures::{StreamExt, stream};
    use iced_runtime::futures::subscription;
    let (mut app, _) = start_reset().await;
    let old = app.account_generation;
    dispatch(&mut app, Message::ResetUsed(old, Err("offline".into()))).await;
    dispatch(&mut app, Message::ToggleSettings).await;
    let updates = app.usage_subscription(app.harness.as_ref().unwrap());
    let mut messages = stream::select_all(
        subscription::into_recipes(updates)
            .into_iter()
            .map(|recipe| recipe.stream(stream::pending().boxed())),
    );
    let start = tokio::time::Instant::now();
    let mut retried = false;
    while app.resets.busy() {
        let message = messages.next().await.unwrap();
        retried |= matches!(message, Message::ResetCredits(..)) && start.elapsed() > Duration::ZERO;
        dispatch(&mut app, message).await;
        assert!(start.elapsed() <= account_limits::CONFIRM_DURATION);
    }
    assert!(retried);
    assert_eq!(status(&app), ResetCheck::Unavailable);

    dispatch(&mut app, Message::ToggleSettings).await;
    let generation = app.account_generation;
    dispatch(&mut app, credits(generation, &[("second", "available")])).await;
    assert_eq!(status(&app), ResetCheck::StillAvailable);
    dispatch(&mut app, Message::CheckReset(generation)).await;
    let retry = app.account_generation;
    let selected = |status| credits(retry, &[("second", status)]);
    dispatch(&mut app, selected("expired")).await;
    dispatch(&mut app, usage(retry, 100, 100)).await;
    dispatch(&mut app, credits(retry, &[])).await;
    assert!(app.resets.busy());
    dispatch(&mut app, selected("redeemed")).await;
    assert_eq!(status(&app), ResetCheck::Redeemed);
    dispatch(&mut app, selected("available")).await;
    assert!(matches!(&app.resets.list, Some(Ok(list)) if list.is_empty()));
}
