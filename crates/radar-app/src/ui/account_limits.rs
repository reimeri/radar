use super::*;
use iced::widget::{column, progress_bar, svg};
use radar_core::auth::limits::Window;
use std::fmt::Write;
use std::sync::Mutex;
use tokio::time::Instant;

pub(super) const CONFIRM_DURATION: Duration = Duration::from_secs(10);
const CONFIRM_INTERVAL: Duration = Duration::from_secs(2);

#[derive(PartialEq)]
struct RingsKey {
    five_hour: Option<u8>,
    weekly: Option<u8>,
    border: [u8; 4],
    accent: [u8; 4],
    warning: [u8; 4],
}

fn rings_handle(
    five_hour: Option<Window>,
    weekly: Option<Window>,
    colors: &theme::Colors,
) -> svg::Handle {
    static CACHE: Mutex<Option<(RingsKey, svg::Handle)>> = Mutex::new(None);
    let key = RingsKey {
        five_hour: five_hour.map(|w| w.remaining),
        weekly: weekly.map(|w| w.remaining),
        border: colors.border.into_rgba8(),
        accent: colors.accent.into_rgba8(),
        warning: colors.warning.into_rgba8(),
    };
    let mut cache = CACHE.lock().expect("rings cache");
    if let Some((cached_key, handle)) = cache.as_ref()
        && *cached_key == key
    {
        return handle.clone();
    }
    let mut rings = String::from(
        r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 34 34"><g fill="none" stroke-width="1.7" transform="rotate(-90 17 17)">"#,
    );
    for (radius, window, color) in [
        (16., five_hour, colors.accent),
        (12.6, weekly, colors.warning),
    ] {
        if let Some(window) = window {
            write!(
                rings,
                r#"<circle cx="17" cy="17" r="{radius}" stroke="{}"/>"#,
                colors.border
            )
            .unwrap();
            if window.remaining > 0 {
                let length = std::f32::consts::TAU * radius;
                let filled = length * f32::from(window.remaining) / 100.;
                write!(
                    rings,
                    r#"<circle cx="17" cy="17" r="{radius}" stroke="{color}" stroke-dasharray="{filled} {length}"/>"#
                )
                .unwrap();
            }
        }
    }
    rings.push_str("</g></svg>");
    let handle = svg::Handle::from_memory(rings.into_bytes());
    *cache = Some((key, handle.clone()));
    handle
}

#[derive(Clone, Copy, Hash)]
enum Query {
    Limits,
    Resets,
}

#[derive(Default)]
pub(super) struct Resets {
    pub list: Option<Result<Vec<ResetCredit>, String>>,
    pub state: ResetState,
    request_ids: HashMap<String, String>,
    redeemed: HashSet<String>,
}

#[derive(Default)]
pub(super) enum ResetState {
    #[default]
    Idle,
    Applying(ResetCredit, Option<AccountLimits>),
    Reported(ResetOutcome),
    Unconfirmed(Verification),
}

pub(super) struct Verification {
    at_ms: i64,
    credit: ResetCredit,
    before: Option<AccountLimits>,
    pub error: String,
    pub status: ResetCheck,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ResetCheck {
    Checking(Instant),
    Redeemed,
    LikelyApplied,
    StillAvailable,
    NoLongerAvailable,
    Unavailable,
}

impl Verification {
    pub(super) fn can_recheck(&self) -> bool {
        !matches!(self.status, ResetCheck::Checking(_) | ResetCheck::Redeemed)
    }

    fn usage_restored(&self, limits: &Option<Result<AccountLimits, String>>) -> bool {
        let (Some(before), Some(Ok(after))) = (&self.before, limits) else {
            return false;
        };
        let now = radar_core::store::now();
        let restored = |old: Option<Window>, new: Option<Window>| {
            old.zip(new).is_some_and(|(old, new)| {
                old.resets_at.is_some_and(|at| at > now) && new.remaining > old.remaining
            })
        };
        self.credit.available_at(chrono::Utc::now())
            && (restored(before.five_hour, after.five_hour)
                || restored(before.weekly, after.weekly))
    }
}

impl Resets {
    pub(super) fn checking_since(&self) -> Option<Instant> {
        if let ResetState::Unconfirmed(check) = &self.state
            && let ResetCheck::Checking(start) = check.status
        {
            return Some(start);
        }
        None
    }

    pub(super) fn busy(&self) -> bool {
        matches!(self.state, ResetState::Applying(..)) || self.checking_since().is_some()
    }

    pub(super) fn update_credits(&mut self, credits: Result<ResetCredits, String>) -> Option<i64> {
        let mut redeemed_at = None;
        self.list = Some(credits.map(|credits| {
            if let ResetState::Unconfirmed(check) = &mut self.state
                && let Some(credit) = credits.get(&check.credit.id)
            {
                if credit.redeemed() {
                    if check.status != ResetCheck::Redeemed {
                        redeemed_at = Some(check.at_ms);
                    }
                    check.status = ResetCheck::Redeemed;
                    self.redeemed.insert(credit.id.clone());
                    self.request_ids.remove(&credit.id);
                } else if !credit.available_at(chrono::Utc::now()) {
                    check.credit = credit.clone();
                }
            }
            let mut available = credits.into_available();
            available.retain(|c| !self.redeemed.contains(&c.id));
            available
        }));
        redeemed_at
    }
}

fn poll(
    data: &(Updates, u64, Query, WindowFocus, bool),
) -> iced::futures::stream::BoxStream<'static, Message> {
    let (Updates(harness), generation, query, focus, checking) = data.clone();
    let auth = harness.auth.clone();
    Box::pin(iced::stream::channel(1, async move |mut output| {
        loop {
            let message = match query {
                Query::Limits => Message::AccountLimits(
                    generation,
                    auth.account_limits().await.map_err(|e| format!("{e:#}")),
                ),
                Query::Resets => Message::ResetCredits(
                    generation,
                    auth.reset_credits().await.map_err(|e| format!("{e:#}")),
                ),
            };
            if output.send(message).await.is_err() {
                break;
            }
            if checking {
                tokio::time::sleep(CONFIRM_INTERVAL).await;
            } else {
                focus
                    .wait(Duration::from_secs(60), Duration::from_secs(300))
                    .await;
            }
        }
    }))
}

fn reset_label(window: Window, now: u64) -> String {
    let Some(at) = window.resets_at else {
        return "Reset time not reported".into();
    };
    if at <= now {
        return "Reset due · awaiting update".into();
    }
    format!("Resets in {}", countdown(at - now))
}

pub(super) fn countdown(seconds: u64) -> String {
    let mins = seconds.div_ceil(60);
    match mins {
        0..60 => format!("{mins}m"),
        60..1440 => format!("{}h {}m", mins / 60, mins % 60),
        _ => format!("{}d {}h", mins / 1440, mins % 1440 / 60),
    }
}

impl App {
    pub(super) fn save_limits(
        &mut self,
        write: impl FnOnce(&Store, &str) -> anyhow::Result<()> + Send + 'static,
    ) {
        let Some(account) = self.activity_panel.limit_account.clone() else {
            return;
        };
        let store = self
            .harness
            .as_ref()
            .expect("authenticated account")
            .store
            .clone();
        self.tasks
            .push(self.io.run_in([Lane::Maintenance], move || {
                Message::External(
                    write(&store, &account)
                        .map_err(|e| storage_error("Could not save usage limit history.", e)),
                )
            }));
    }

    pub(super) fn usage_subscription(&self, harness: &Arc<Harness>) -> Subscription<Message> {
        let checking = self.resets.checking_since().is_some();
        let generation = self.account_generation;
        let updates = Updates(harness.clone());
        let focus = &self.focus;
        let query = |kind| {
            Subscription::run_with(
                (updates.clone(), generation, kind, focus.clone(), checking),
                poll,
            )
        };
        let mut subscriptions = vec![query(Query::Limits)];
        if self.account_tab_open() || checking {
            subscriptions.push(query(Query::Resets));
        }
        if checking {
            subscriptions.push(
                iced::time::every(CONFIRM_DURATION)
                    .with(generation)
                    .map(|(generation, _)| Message::ResetCheckElapsed(generation)),
            );
        }
        Subscription::batch(subscriptions)
    }

    pub(super) fn account_tab_open(&self) -> bool {
        self.right_panel == Some(RightPanel::Settings) && self.settings_tab == SettingsTab::Account
    }

    pub(super) fn use_reset(&mut self, id: String) -> Task<Message> {
        self.modal = None;
        let credits = self.resets.list.as_ref().and_then(|r| r.as_ref().ok());
        let Some(credit) = credits.and_then(|list| {
            list.iter()
                .find(|c| c.id == id && c.available_at(chrono::Utc::now()))
        }) else {
            self.resets.state = ResetState::Reported(ResetOutcome::NoCredit);
            return Task::none();
        };
        let auth = self
            .harness
            .as_ref()
            .expect("authenticated account")
            .auth
            .clone();
        let generation = self.account_generation;
        let request_id = self
            .resets
            .request_ids
            .entry(id.clone())
            .or_insert_with(radar_core::store::id)
            .clone();
        let before = self
            .account_limits
            .as_ref()
            .and_then(|r| r.as_ref().ok())
            .cloned();
        self.resets.state = ResetState::Applying(credit.clone(), before);
        Task::perform(
            async move {
                auth.use_reset(&id, &request_id)
                    .await
                    .map_err(|e| format!("{e:#}"))
            },
            move |result| Message::ResetUsed(generation, result),
        )
    }

    pub(super) fn reset_used(&mut self, result: Result<ResetOutcome, String>) {
        let ResetState::Applying(credit, before) = std::mem::take(&mut self.resets.state) else {
            unreachable!("pending reset")
        };
        let at_ms = chrono::Utc::now().timestamp_millis();
        self.resets.state = match result {
            Ok(outcome) => {
                if outcome == ResetOutcome::Reset {
                    self.save_limits(move |store, account| {
                        store.record_limit_reset(account, at_ms, false)
                    });
                }
                self.resets.request_ids.remove(&credit.id);
                if matches!(outcome, ResetOutcome::Reset | ResetOutcome::AlreadyRedeemed) {
                    self.resets.redeemed.insert(credit.id);
                }
                ResetState::Reported(outcome)
            }
            Err(error) => ResetState::Unconfirmed(Verification {
                at_ms,
                credit,
                before,
                error,
                status: ResetCheck::Checking(Instant::now()),
            }),
        };
        self.refresh_usage();
    }

    pub(super) fn refresh_usage(&mut self) {
        self.account_generation += 1;
        self.account_limits = None;
        self.resets.list = None;
        self.show_usage_details = false;
    }

    pub(super) fn usage_errors(&self) -> (Option<&String>, Option<&String>) {
        (
            self.account_limits.as_ref().and_then(|r| r.as_ref().err()),
            self.resets.list.as_ref().and_then(|r| r.as_ref().err()),
        )
    }

    pub(super) fn reconcile_reset(&mut self, timeout: bool) {
        let ResetState::Unconfirmed(check) = &mut self.resets.state else {
            if self.usage_errors() == (None, None) {
                self.show_usage_details = false;
            }
            return;
        };
        if matches!(
            check.status,
            ResetCheck::Redeemed | ResetCheck::LikelyApplied
        ) {
            return;
        }

        let Some(Ok(credits)) = &self.resets.list else {
            if timeout {
                check.status = ResetCheck::Unavailable;
            }
            return;
        };
        let now = chrono::Utc::now();
        let available = credits
            .iter()
            .any(|c| c.id == check.credit.id && c.available_at(now));
        if !available && check.usage_restored(&self.account_limits) {
            check.status = ResetCheck::LikelyApplied;
            let at = check.at_ms;
            self.save_limits(move |store, account| store.record_limit_reset(account, at, true));
        } else if timeout || !matches!(check.status, ResetCheck::Checking(_)) {
            check.status = if available {
                ResetCheck::StillAvailable
            } else {
                ResetCheck::NoLongerAvailable
            };
        }
    }

    pub(super) fn settings_control(&self) -> Element<'_, Message> {
        let open = self.right_panel == Some(RightPanel::Settings);
        if self.account.is_none() {
            return rail_button(
                Icon::Settings.view(24.),
                "Settings",
                open,
                Message::ToggleSettings,
            );
        }

        const SIZE: f32 = 42.;
        let colors = &self.preset().colors;
        let mut icon = Icon::Settings.view(24.);
        if let Some(Ok(limits)) = &self.account_limits
            && limits.has_windows()
        {
            icon = stack![
                svg(rings_handle(limits.five_hour, limits.weekly, colors))
                    .width(SIZE)
                    .height(SIZE),
                Icon::SettingsInRings.view(SIZE),
            ]
            .into();
        }

        let button = theme::button(container(icon).center(SIZE))
            .padding(0)
            .style(if open { secondary } else { theme::text_button })
            .on_press(Message::ToggleSettings);
        let details = column![
            row![
                theme::primary_label("Account limits").size(16).width(Fill),
                text("REMAINING")
                    .size(10)
                    .font(iced::Font::MONOSPACE)
                    .style(theme::muted)
            ]
            .align_y(iced::Center),
            self.limit_rows()
        ]
        .spacing(15)
        .width(234);
        tooltip(
            button,
            container(container(details).padding(16).style(card))
                .padding(iced::Padding::ZERO.bottom(10)),
            tooltip::Position::Left,
        )
        .gap(8)
        .padding(0)
        .style(container::transparent)
        .into()
    }

    pub(super) fn limit_rows(&self) -> widget::Column<'_, Message> {
        let mut details = column![].spacing(15);
        let checking = self.resets.checking_since();
        let previous = match &self.resets.state {
            ResetState::Unconfirmed(attempt) if checking.is_some() => attempt.before.as_ref(),
            _ => None,
        };
        let limits = match (&self.account_limits, previous) {
            (Some(Ok(limits)), _) | (_, Some(limits)) => limits,
            (None, _) => {
                return details.push(text("Checking limits…").size(13).style(theme::muted));
            }
            (Some(Err(_)), _) => {
                return details.push(
                    text("Limits unavailable. Retrying automatically.")
                        .size(13)
                        .style(theme::muted),
                );
            }
        };
        if !limits.has_windows() {
            return details.push(
                text("No 5-hour or weekly limits reported.")
                    .size(13)
                    .style(theme::muted),
            );
        }
        let colors = &self.preset().colors;
        let now = radar_core::store::now();
        for (label, window, color) in [
            ("5-hour", limits.five_hour, colors.accent),
            ("Weekly", limits.weekly, colors.warning),
        ] {
            let Some(window) = window else { continue };
            let heading = row![
                text(label).size(13).width(Fill),
                text(format!("{}%", window.remaining)).size(14).color(color)
            ];
            let track = colors.border;
            let bar = progress_bar(0.0..=100., f32::from(window.remaining))
                .length(Fill)
                .girth(4)
                .style(move |_| {
                    let (track, color) = if let Some(start) = checking {
                        let pulse = (start.elapsed().as_secs_f32() * 5.).cos() * 0.5 + 0.5;
                        (
                            iced::theme::palette::mix(track, color, 0.2 * pulse),
                            color.scale_alpha(0.5 + 0.5 * pulse),
                        )
                    } else {
                        (track, color)
                    };
                    progress_bar::Style {
                        background: track.into(),
                        bar: color.into(),
                        border: iced::border::rounded(2),
                    }
                });
            details = details.push(
                column![
                    heading,
                    bar,
                    text(reset_label(window, now)).size(12).style(theme::muted)
                ]
                .spacing(6),
            );
        }
        details
    }
}
