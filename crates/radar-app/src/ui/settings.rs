use super::panels::{SECTION_INSET, caption, feedback_action, feedback_bar, section_bar};
use super::{
    App, Message, ResetCheck, ResetOutcome, ResetState, SettingsTab, right_panel_header,
    text_menu::Input,
};
use crate::{ellipsized_text::ellipsized_text, icons::Icon, scrollbar::scroll, theme};
use iced::{
    Center, Element, Fill, Right,
    widget::{Column, column, container, row, rule, slider, space, svg, text},
};
use radar_core::{
    agent::subagents::Profile,
    image_tools::{Backend, DEFAULT_API_MODEL, QUALITIES},
    models::{MODELS, model},
    store::{COMPACT_PERCENT_RANGE, CONTEXT_LIMIT_RANGE, Settings, Store},
};
use std::collections::{HashMap, HashSet};

pub(super) enum SignIn {
    Compact,
    Standard,
    Welcome,
}

fn context_limit(raw: &str) -> Result<Option<u64>, &'static str> {
    let raw = raw.trim();
    if raw.is_empty() {
        return Ok(None);
    }
    let limit = raw
        .parse()
        .map_err(|_| "Use digits only (e.g. 128000) or leave blank.")?;
    if !CONTEXT_LIMIT_RANGE.contains(&limit) {
        return Err("Enter 8,000–2,000,000 tokens or leave blank.");
    }
    Ok(Some(limit))
}

fn compact_percent(raw: &str) -> Result<u8, &'static str> {
    raw.trim()
        .parse()
        .ok()
        .filter(|n| COMPACT_PERCENT_RANGE.contains(n))
        .ok_or("Enter a whole number from 30 to 95.")
}

fn field_row<'a>(
    field: Input,
    content: impl Into<Element<'a, Message>>,
    error: Option<&'static str>,
) -> Element<'a, Message> {
    let mut row = column![content.into()].spacing(4);
    if let Some(message) = error {
        row = row.push(
            container(Icon::CircleAlert.label(message, 12.))
                .padding(iced::Padding::from([0, SECTION_INSET]).bottom(8))
                .style(|t| container::Style::default().color(theme::colors(t).danger)),
        );
    }
    container(row).id(format!("row-{}", field.id())).into()
}

pub(super) fn context_limits(settings: &Settings) -> HashMap<&'static str, String> {
    MODELS
        .iter()
        .map(|model| {
            let value = settings.models[model.family].context_limit;
            (
                model.id,
                value.map_or_else(String::new, |limit| limit.to_string()),
            )
        })
        .collect()
}

#[derive(Clone, Copy, PartialEq)]
struct EffortChoice<'a>(&'a str);

impl std::fmt::Display for EffortChoice<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(super::effort_name(self.0))
    }
}

fn effort_dropdown<'a>(
    model: &radar_core::models::Model,
    selected: &'a str,
    on_selected: impl Fn(String) -> Message + 'a,
) -> Element<'a, Message> {
    theme::dropdown(
        model
            .efforts
            .iter()
            .copied()
            .map(EffortChoice)
            .collect::<Vec<_>>(),
        Some(EffortChoice(selected)),
        move |e| on_selected(e.0.into()),
    )
    .into()
}

#[derive(Clone, Copy, PartialEq)]
struct DictionaryChoice<'a> {
    language: &'a str,
    missing: bool,
}

impl std::fmt::Display for DictionaryChoice<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.language)?;
        if self.missing {
            f.write_str(" (not found)")?;
        }
        Ok(())
    }
}

fn section(label: &'static str) -> Element<'static, Message> {
    section_bar(caption(label))
}

fn reset_expiry(remaining: chrono::TimeDelta) -> String {
    if remaining <= chrono::TimeDelta::zero() {
        return "Expired".into();
    }
    let mins = remaining.num_minutes();
    match mins {
        0 => "Expires in <1min".into(),
        1..60 => format!("Expires in {mins}min"),
        60..1440 if mins % 60 == 0 => format!("Expires in {}h", mins / 60),
        60..1440 => format!("Expires in {}h {}min", mins / 60, mins % 60),
        _ => format!("Expires in {}d", remaining.num_days()),
    }
}

fn status(label: &'static str, active: bool) -> Element<'static, Message> {
    container(text(label).size(11))
        .padding([3, 8])
        .style(move |t| {
            let c = theme::colors(t);
            let color = if active { c.success } else { c.muted };
            let badge = theme::badge_colors(c.panel, color);
            container::background(badge.color)
                .color(badge.text)
                .border(iced::border::rounded(12))
        })
        .into()
}

impl App {
    pub(super) fn settings_to_save(&self) -> Result<Settings, (SettingsTab, Input)> {
        let mut settings = self.settings.clone();
        for model in MODELS {
            let limit = context_limit(&self.context_limits[model.id])
                .map_err(|_| (SettingsTab::Models, Input::Context(model.id)))?;
            settings
                .models
                .get_mut(model.family)
                .expect("catalog model")
                .context_limit = limit;
        }
        settings.compact_percent = compact_percent(&self.threshold_text)
            .map_err(|_| (SettingsTab::General, Input::Threshold))?;
        if !settings.images.valid_model_id() {
            return Err((SettingsTab::Images, Input::Model));
        }
        Ok(settings)
    }

    pub(super) fn settings_panel(&self) -> Element<'_, Message> {
        let tabs = super::panels::tabs(
            self.settings_tab,
            [
                (SettingsTab::Account, "Account"),
                (SettingsTab::General, "General"),
                (SettingsTab::Models, "Models"),
                (SettingsTab::Images, "Images"),
            ],
            13,
            Message::SettingsTab,
        );
        let header = column![right_panel_header("Settings"), tabs].spacing(12);
        let settings = match self.settings_tab {
            SettingsTab::Account => self.account_settings(),
            SettingsTab::General => self.general_settings(),
            SettingsTab::Images => self.image_settings(),
            SettingsTab::Models => self.model_settings_table(),
        };
        let mut panel_content =
            column![header, scroll(settings).id("settings").height(Fill)].spacing(14);
        if self.settings_tab != SettingsTab::Account {
            let save = theme::primary_action(if self.pending_settings.is_some() {
                "Saving…"
            } else {
                "Save"
            })
            .on_press_maybe(
                self.pending_settings
                    .is_none()
                    .then_some(Message::ApplySettings),
            );
            let actions = row![
                space().width(Fill),
                theme::cancel("Cancel").on_press(Message::CancelSettings),
                save
            ]
            .spacing(8);
            panel_content = panel_content.push(
                container(column![rule::horizontal(1), actions].spacing(10))
                    .padding(iced::Padding::ZERO.right(crate::scrollbar::GUTTER)),
            );
        }
        self.panel_container(panel_content)
    }

    fn model_settings_table<'a>(&'a self) -> Column<'a, Message> {
        let colors = &self.preset().colors;
        let control_width = (self.panel_width() * 0.28).clamp(108., 140.);
        let compact = self.panel_width() - 2. * control_width < 182.;
        let tracks = |name: Element<'a, Message>, control: Element<'a, Message>, effort, fast| {
            row![
                container(name).width(Fill),
                container(control).width(control_width),
                container(effort).width(control_width),
                container(fast).center_x(44),
            ]
            .spacing(6)
            .align_y(Center)
        };
        let compact_row = |name: Element<'a, Message>,
                           controls: iced::widget::Row<'a, Message>,
                           fast: Element<'a, Message>| {
            column![
                row![
                    container(name).width(Fill),
                    text("Fast").size(12).style(theme::muted),
                    container(fast).center_x(44)
                ]
                .align_y(Center)
                .spacing(6),
                controls.spacing(6),
            ]
            .spacing(7)
            .padding([8, SECTION_INSET])
        };
        let name_cell = |icon: Element<'a, Message>, label: &'static str| {
            row![container(icon).center_x(16), text(label).size(16)]
                .spacing(6)
                .align_y(Center)
        };
        let heading = |label| caption(label).into();
        let mut table = column![if compact {
            section("MODEL DEFAULTS")
        } else {
            section_bar(tracks(
                heading("MODEL"),
                heading("CONTEXT"),
                heading("DEFAULT EFFORT"),
                heading("FAST"),
            ))
        }];
        for model in MODELS {
            let defaults = &self.settings.models[model.family];
            let name = column![
                name_cell(super::model_icon(model, colors).into(), model.name),
                ellipsized_text(model.id, 11., Some(colors.muted))
            ]
            .spacing(2);
            let field = Input::Context(model.id);
            let value = &self.context_limits[model.id];
            let error = self
                .show_settings_errors
                .then(|| context_limit(value).err())
                .flatten();
            let context = field
                .view(&model.context_limit.to_string(), value)
                .size(13)
                .padding([7, 6])
                .style(theme::validated_input(error.is_some()));
            let effort = effort_dropdown(model, &defaults.effort, move |effort| {
                Message::ModelEffort(model.family.into(), effort)
            });
            let fast = theme::switch(defaults.fast).on_toggle_maybe(
                model
                    .supports_fast
                    .then_some(move |on| Message::ModelFast(model.family.into(), on)),
            );
            let controls: Element<'_, Message> = if compact {
                compact_row(
                    name.into(),
                    row![
                        column![caption("CONTEXT"), context].spacing(3).width(Fill),
                        column![caption("DEFAULT EFFORT"), effort]
                            .spacing(3)
                            .width(Fill)
                    ],
                    fast.into(),
                )
                .into()
            } else {
                tracks(name.into(), context.into(), effort, fast.into())
                    .padding([8, SECTION_INSET])
                    .into()
            };
            table = table
                .push(field_row(field, controls, error))
                .push(rule::horizontal(1));
        }
        table = table.push(space().height(12));
        if !compact {
            table = table.push(section_bar(tracks(
                heading("SUBAGENT"),
                heading("MODEL"),
                heading("EFFORT"),
                heading("FAST"),
            )));
        }
        for profile in Profile::ALL {
            let config = &self.settings.subagents[&profile];
            let selected = model(&config.model).expect("catalog model");
            let (icon, color) = match profile {
                Profile::Review => (Icon::BookOpen, colors.warning),
                Profile::Explore => (Icon::Map, colors.accent),
            };
            let name = name_cell(icon.colored(14., color), profile.label());
            let model = theme::dropdown(MODELS, Some(selected), move |m| {
                Message::SubagentModel(profile, m)
            });
            let effort = effort_dropdown(selected, &config.effort, move |e| {
                Message::SubagentEffort(profile, e)
            });
            let fast = theme::switch(config.fast).on_toggle_maybe(
                selected
                    .supports_fast
                    .then_some(move |on| Message::SubagentFast(profile, on)),
            );
            table = if compact {
                table.push(compact_row(name.into(), row![model, effort], fast.into()))
            } else {
                table.push(
                    tracks(name.into(), model.into(), effort, fast.into())
                        .padding([8, SECTION_INSET]),
                )
            }
            .push(rule::horizontal(1));
        }
        table
    }

    pub(super) fn sign_in_controls(&self, layout: SignIn) -> Element<'_, Message> {
        if self.login_cancel.is_none() {
            let login = self.harness.as_ref().map(|_| Message::Login);
            let label = "Sign in with ChatGPT";
            let button = match layout {
                SignIn::Compact => {
                    return super::rail_button(Icon::LogIn.view(18.), label, true, login);
                }
                SignIn::Standard => theme::button(Icon::LogIn.label(label, 14.))
                    .style(theme::primary)
                    .padding([8, 12]),
                SignIn::Welcome => theme::button(
                    container(Icon::LogIn.label(theme::primary_label(label), 15.))
                        .center_x(Fill)
                        .center_y(46),
                )
                .padding(0)
                .style(theme::palette_action),
            };
            return button.on_press_maybe(login).into();
        }

        let copy = self
            .login_url
            .as_ref()
            .map(|url| Message::Copy(url.clone()));
        let copy_label = "Copy login URL";
        let cancel_label = "Cancel login";
        if matches!(layout, SignIn::Compact) {
            return column![]
                .push(copy.map(|m| super::rail_button(Icon::Copy.view(18.), copy_label, false, m)))
                .push(super::rail_button(
                    Icon::X.view(18.),
                    cancel_label,
                    false,
                    Message::CancelLogin,
                ))
                .spacing(6)
                .into();
        }
        column![
            text("Finish sign-in in your browser.").size(14),
            row![]
                .push(copy.map(|m| theme::action(copy_label).on_press(m)))
                .push(theme::cancel(cancel_label).on_press(Message::CancelLogin))
                .spacing(6)
                .wrap()
                .align_x(Center)
        ]
        .spacing(8)
        .align_x(Center)
        .into()
    }

    fn account_settings(&self) -> Column<'_, Message> {
        let subscription: Element<'_, Message> = if let Some(account) = &self.account {
            row![
                column![
                    row![text("ChatGPT").size(16), status("Signed in", true)]
                        .spacing(6)
                        .align_y(Center)
                        .wrap(),
                    ellipsized_text(account, 13., Some(self.preset().colors.muted))
                ]
                .spacing(4)
                .width(Fill),
                theme::button(Icon::LogOut.label(text("Sign out").size(13), 14.))
                    .padding([7, 9])
                    .style(theme::panel_secondary)
                    .on_press_maybe(
                        (!matches!(self.resets.state, ResetState::Applying(..)))
                            .then_some(Message::Logout)
                    ),
            ]
            .spacing(8)
            .align_y(Center)
            .into()
        } else {
            self.sign_in_controls(SignIn::Standard)
        };
        let configured = self.api_key_configured;
        let draft = Store::validate_api_key(&self.api_key_draft);
        let key_error = draft.err();
        let key = Input::Key
            .view(
                if configured {
                    "Enter a replacement key"
                } else {
                    "Enter API key"
                },
                &self.api_key_draft,
            )
            .style(theme::validated_input(key_error.is_some()))
            .size(13)
            .padding(8);
        let usage = self.account_limits.as_ref().and_then(|r| r.as_ref().ok());
        let plan = usage.and_then(|limits| limits.plan_type.as_deref());
        let show_limits = self.account.is_some()
            && (usage.is_none_or(|limits| limits.has_windows())
                || !matches!(self.resets.state, ResetState::Idle)
                || !matches!(&self.resets.list, Some(Ok(credits)) if credits.is_empty()));
        let subscription = column![subscription]
            .spacing(14)
            .push(show_limits.then(|| self.usage_rows()));
        let key_row = row![
            key,
            theme::primary_action("Save key").on_press_maybe(
                draft
                    .is_ok_and(|key| !key.is_empty())
                    .then_some(Message::SaveApiKey)
            )
        ]
        .push(configured.then(|| {
            super::panel_tip(
                theme::button(Icon::Trash2.view(16.))
                    .padding(8)
                    .style(theme::danger_text)
                    .on_press(Message::RemoveApiKey),
                "Remove saved API key",
                iced::widget::tooltip::Position::Bottom,
            )
        }))
        .spacing(8)
        .align_y(Center);
        column![
            section_bar(
                row![caption("CHATGPT SUBSCRIPTION").width(Fill)]
                    .push(plan.map(|p| caption(p.replace('_', " ").to_uppercase())))
            ),
            subscription,
            rule::horizontal(1),
            section("OPENAI API KEY / IMAGES ONLY"),
            row![
                text("Private key").size(16),
                status(if configured { "Saved" } else { "Not saved" }, configured)
            ]
            .spacing(8)
            .align_y(Center),
            field_row(Input::Key, key_row, key_error)
        ]
        .spacing(14)
    }

    fn usage_rows(&self) -> Column<'_, Message> {
        let (limits, credits) = self.usage_errors();
        let show_limits = limits.is_none() || self.resets.checking_since().is_some();
        let heading = row![caption("USAGE LIMITS").width(Fill)]
            .push(show_limits.then(|| caption("REMAINING")));
        let mut rows = column![section_bar(heading)].spacing(10);
        if show_limits {
            rows = rows.push(self.limit_rows());
        }
        let warning = match (limits, credits) {
            _ if self.resets.busy() => None,
            (Some(_), Some(_)) => Some("Usage data unavailable"),
            (Some(_), None) => Some("Usage limits unavailable"),
            (None, Some(_)) => Some("Reset credits unavailable"),
            (None, None) => None,
        };
        rows = rows.push(self.reset_feedback(warning.is_none()));
        if let Some(title) = warning {
            let line = row![
                Icon::CircleAlert.view(16.),
                column![
                    theme::primary_label(title).size(13),
                    text("Retrying automatically").size(12).style(theme::muted),
                ]
                .width(Fill)
                .spacing(3),
                self.usage_details_button(),
            ]
            .spacing(8)
            .align_y(Center);
            rows = rows.push(feedback_bar(line, self.preset().colors.warning));
        }
        if self.show_usage_details {
            let reset_error = match &self.resets.state {
                ResetState::Unconfirmed(attempt) => Some(&attempt.error),
                _ => None,
            };
            let mut seen = HashSet::new();
            for error in [reset_error, limits, credits].into_iter().flatten() {
                if seen.insert(error) {
                    rows = rows.push(
                        text(error.as_str())
                            .size(12)
                            .style(theme::muted)
                            .wrapping(text::Wrapping::WordOrGlyph),
                    );
                }
            }
        }
        if !self.resets.busy() {
            rows = rows.push(self.reset_rows());
        }
        rows
    }

    fn usage_details_button(&self) -> Element<'static, Message> {
        let (icon, hint) = if self.show_usage_details {
            (Icon::ChevronUp, "Hide error details")
        } else {
            (Icon::Info, "Show error details")
        };
        feedback_action(icon, hint, Message::ToggleUsageDetails)
    }

    fn reset_feedback(&self, show_details_button: bool) -> Option<Element<'_, Message>> {
        let colors = &self.preset().colors;
        let warning = |label| (Icon::CircleAlert, label, colors.warning);
        let success = |label| (Icon::Check, label, colors.success);
        let loading = |label| (Icon::LoaderCircle, label, colors.accent);
        let (icon, label, tint) = match &self.resets.state {
            ResetState::Idle => return None,
            ResetState::Applying(..) => loading("Applying reset…"),
            ResetState::Reported(outcome) => match outcome {
                ResetOutcome::Reset => success("Reset applied"),
                ResetOutcome::AlreadyRedeemed => (Icon::Info, "Reset already used", colors.muted),
                ResetOutcome::NoCredit => warning("Reset no longer available"),
                ResetOutcome::NothingToReset => {
                    (Icon::Info, "No limits eligible for reset", colors.muted)
                }
            },
            ResetState::Unconfirmed(check) => match check.status {
                ResetCheck::Checking(_) => loading("Confirming reset…"),
                ResetCheck::Redeemed => success("Reset credit used"),
                ResetCheck::LikelyApplied => success("Reset likely applied"),
                ResetCheck::StillAvailable => warning("Reset still available"),
                ResetCheck::NoLongerAvailable => warning("Reset no longer available"),
                ResetCheck::Unavailable => warning("Reset not confirmed"),
            },
        };
        let mut line = row![
            container(icon.spinning(16., self.resets.busy())).center_y(26),
            theme::primary_label(label).size(13).width(Fill),
        ]
        .align_y(Center)
        .spacing(8);
        if let ResetState::Unconfirmed(attempt) = &self.resets.state {
            if attempt.can_recheck() {
                line = line.push(feedback_action(
                    Icon::RefreshCw,
                    "Check again",
                    Message::CheckReset(self.account_generation),
                ));
            }
            if show_details_button {
                line = line.push(self.usage_details_button());
            }
        }
        Some(feedback_bar(line, tint))
    }

    fn reset_rows(&self) -> Option<Column<'_, Message>> {
        let mut rows = column![caption("AVAILABLE RESETS")].spacing(8);
        let detail = |label| text(label).size(12).style(theme::muted);
        match &self.resets.list {
            None => rows = rows.push(detail("Checking for resets…".into())),
            Some(Err(_)) => return None,
            Some(Ok(credits)) if credits.is_empty() => {
                rows = rows.push(detail("No resets available.".into()))
            }
            Some(Ok(credits)) => {
                let now = chrono::Utc::now();
                for credit in credits {
                    let expiry = match credit.expires_at {
                        Some(date) => reset_expiry(date - now),
                        None => "No expiration date".into(),
                    };
                    rows = rows.push(
                        row![
                            column![
                                text(credit.title.as_deref().unwrap_or("Usage limit reset"))
                                    .size(14),
                                detail(expiry)
                            ]
                            .spacing(3)
                            .width(Fill),
                            theme::action("Use reset")
                                .padding([6, 9])
                                .style(theme::panel_secondary)
                                .on_press_maybe(credit.available_at(now).then(|| {
                                    Message::UseReset(self.account_generation, credit.id.clone())
                                }))
                        ]
                        .spacing(8)
                        .align_y(Center),
                    );
                }
            }
        }
        Some(rows)
    }

    fn preference_row<'a>(
        &self,
        label: &'static str,
        control: impl Into<Element<'a, Message>>,
    ) -> iced::widget::Row<'a, Message> {
        let control_width = (self.panel_width() * 0.36).clamp(84., 176.);
        row![
            text(label).size(14).width(Fill),
            container(control).align_right(control_width)
        ]
        .padding([7, 4])
        .spacing(8)
        .align_y(Center)
    }

    fn general_settings<'a>(&'a self) -> Column<'a, Message> {
        let appearance = &self.catalog.settings;
        let error = self
            .show_settings_errors
            .then(|| compact_percent(&self.threshold_text).err())
            .flatten();
        let measure = |label, control: Element<'a, Message>, value| {
            row![
                text(label)
                    .size(14)
                    .width((self.panel_width() * 0.32).clamp(76., 180.)),
                control,
                text(format!("{value:.0} px"))
                    .size(12)
                    .style(theme::muted)
                    .width(49)
                    .align_x(Right)
            ]
            .padding([8, 4])
            .spacing(8)
            .align_y(Center)
        };
        column![
            section("SESSION DEFAULTS"),
            self.preference_row(
                "Default model",
                theme::dropdown(MODELS, model(&self.settings.model), |m| Message::Model(
                    m.id.into()
                ))
            ),
            rule::horizontal(1),
            field_row(
                Input::Threshold,
                self.preference_row(
                    "Auto-compact at (%)",
                    Input::Threshold
                        .view("%", &self.threshold_text)
                        .size(13)
                        .padding(8)
                        .style(theme::validated_input(error.is_some()))
                ),
                error,
            ),
            rule::horizontal(1),
            self.preference_row(
                "Restore last session",
                theme::switch(appearance.resume_last).on_toggle(Message::Resume)
            ),
            rule::horizontal(1),
            self.preference_row(
                "Predict next message",
                theme::switch(appearance.predict_next_message)
                    .on_toggle(Message::PredictionsEnabled)
            ),
            space().height(8),
            section("APPEARANCE"),
            row![text("Theme").size(14).width(Fill), self.theme_button()]
                .padding([7, 4])
                .spacing(8)
                .align_y(Center),
            rule::horizontal(1),
            measure(
                "Chat text",
                slider(12.0..=24.0, appearance.font_size, Message::Font)
                    .step(1_f32)
                    .into(),
                appearance.font_size
            ),
            rule::horizontal(1),
            measure(
                "Chat width",
                slider(480.0..=1600.0, appearance.chat_width, Message::ChatWidth)
                    .step(20_f32)
                    .into(),
                appearance.chat_width
            ),
            rule::horizontal(1),
            self.preference_row(
                "Hide working sessions",
                theme::switch(appearance.hide_working_sessions).on_toggle(Message::HideWorking)
            ),
            space().height(8),
            section("SPELL CHECK"),
            self.preference_row(
                "Enable checking",
                theme::switch(self.settings.spellcheck.enabled)
                    .on_toggle(Message::SpellcheckEnabled)
            ),
            self.preference_row("Dictionary", self.dictionary_picker())
        ]
        .spacing(3)
    }

    pub(super) fn discover_dictionaries(&mut self) {
        if self.spellcheck.languages.is_none() {
            let config = &self.catalog.settings.spellcheck;
            self.tasks.push(
                self.spellcheck
                    .check(None, config.enabled.then(|| config.language.clone()))
                    .map(Message::Spellcheck),
            );
        }
    }

    fn dictionary_picker(&self) -> Element<'_, Message> {
        let inventory = self.spellcheck.languages.as_deref();
        let language = &self.settings.spellcheck.language;
        let selected = DictionaryChoice {
            language,
            missing: inventory.is_some_and(|known| !known.contains(language)),
        };
        let options: Vec<_> = inventory
            .into_iter()
            .flatten()
            .map(|language| DictionaryChoice {
                language,
                missing: false,
            })
            .chain(selected.missing.then_some(selected))
            .collect();
        let picker = theme::dropdown(options, Some(selected), |choice| {
            Message::SpellcheckLanguage(choice.language.to_owned())
        });
        if self.settings.spellcheck.enabled
            && *language == self.catalog.settings.spellcheck.language
            && let Some(error) = self.spellcheck.unavailable.as_deref()
        {
            super::panel_tip(picker, error, iced::widget::tooltip::Position::Bottom)
        } else {
            picker.into()
        }
    }

    pub(super) fn image_settings(&self) -> Column<'_, Message> {
        let images = &self.settings.images;
        let colors = &self.preset().colors;
        let inline = self.panel_width() >= 400.;
        let choice = |backend, label, detail| {
            let selected = images.backend == backend;
            let color = if selected {
                colors.accent
            } else {
                colors.muted
            };
            static SELECTED_MARK: std::sync::LazyLock<svg::Handle> = std::sync::LazyLock::new(
                || {
                    svg::Handle::from_memory(
                        br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16" width="16" height="16"><circle cx="8" cy="8" r="7" fill="none" stroke="black" stroke-width="1.5"/><circle cx="8" cy="8" r="4"/></svg>"#.as_slice(),
                    )
                },
            );
            static UNSELECTED_MARK: std::sync::LazyLock<svg::Handle> = std::sync::LazyLock::new(
                || {
                    svg::Handle::from_memory(
                        br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16" width="16" height="16"><circle cx="8" cy="8" r="7" fill="none" stroke="black" stroke-width="1.5"/></svg>"#.as_slice(),
                    )
                },
            );
            let indicator = svg(if selected {
                SELECTED_MARK.clone()
            } else {
                UNSELECTED_MARK.clone()
            })
            .width(16)
            .height(16)
            .style(move |_, _| svg::Style { color: Some(color) });
            let labels = column![
                theme::primary_label(label).size(16),
                text(detail).size(12).style(theme::muted)
            ]
            .spacing(5);
            let content: Element<'_, Message> = if inline {
                row![container(indicator).center_y(21), labels]
                    .spacing(8)
                    .into()
            } else {
                column![indicator, labels].spacing(5).into()
            };
            theme::button(content)
                .width(Fill)
                .height(if inline {
                    68
                } else if self.panel_width() < 360. {
                    108
                } else {
                    90
                })
                .padding(12)
                .style(move |t, s| {
                    let mut style = theme::panel_card_button(t, s);
                    if selected {
                        style.border.color = colors.accent;
                        style.background = Some(colors.secondary.into());
                    }
                    style
                })
                .on_press(Message::ImageBackend(backend))
        };
        let mut settings = column![
            row![
                choice(Backend::Codex, "Codex", "ChatGPT subscription"),
                choice(Backend::Api, "OpenAI API", "Billed separately")
            ]
            .spacing(10)
        ]
        .spacing(14);
        if images.backend == Backend::Api && !self.api_key_configured {
            settings = settings.push(
                row![
                    container(space().width(3).height(20))
                        .style(move |_| container::background(colors.warning)),
                    column![
                        text("API key required.").size(13).style(theme::muted),
                        theme::button(
                            row![
                                text("Add key in Account").size(13).color(colors.accent),
                                Icon::ArrowRight.colored(13., colors.accent)
                            ]
                            .align_y(Center)
                            .spacing(4)
                        )
                        .padding([4, 0])
                        .style(theme::text_button)
                        .on_press(Message::SettingsTab(SettingsTab::Account))
                    ]
                    .spacing(4)
                ]
                .spacing(10),
            );
        }
        let error = (self.show_settings_errors && !images.valid_model_id())
            .then_some("Enter an image model ID without spaces.");
        let mut model_settings = column![
            section("GENERATION & EDITING"),
            field_row(
                Input::Model,
                self.preference_row(
                    "API model",
                    Input::Model
                        .view(DEFAULT_API_MODEL, &images.model)
                        .style(theme::validated_input(error.is_some()))
                        .size(13)
                        .padding(8),
                ),
                error,
            )
        ]
        .spacing(3);
        if images.model != DEFAULT_API_MODEL {
            let reset = theme::button(
                Icon::RotateCcw.label(
                    text("Reset to current default")
                        .size(13)
                        .color(colors.accent),
                    13.,
                ),
            )
            .style(theme::text_button)
            .padding([4, 0])
            .on_press(Message::ResetImageModel);
            model_settings =
                model_settings.push(container(reset).padding([0, 4]).align_right(Fill));
        }
        let output = column![
            section("OUTPUT / BOTH BACKENDS"),
            self.preference_row(
                "Quality",
                theme::dropdown(QUALITIES, Some(images.quality.as_str()), |q| {
                    Message::ImageQuality(q.into())
                }),
            ),
            rule::horizontal(1),
            self.preference_row("Size", text("Automatic").size(13).style(theme::muted))
        ]
        .spacing(3);
        settings.push(model_settings).push(output)
    }
}
