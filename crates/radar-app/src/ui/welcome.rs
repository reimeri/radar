use super::{App, Icon, MODELS, Message, model_icon};
use crate::theme;
use iced::{
    Border, Center, Color, ContentFit, Element, Fill, Theme, border,
    theme::{Base, palette::mix},
    widget::{button, column, container, row, svg, text},
};
use std::sync::LazyLock;

static DARK: LazyLock<svg::Handle> = LazyLock::new(|| preview(true));
static LIGHT: LazyLock<svg::Handle> = LazyLock::new(|| preview(false));

fn preview(dark: bool) -> svg::Handle {
    let color = |night, day| if dark { night } else { day };
    let image = format!(
        include_str!("welcome-preview.svg"),
        background = color("#101011", "#fdfdfe"),
        sidebar = color("#232326", "#e6e8ed"),
        bubble = color("#28292d", "#e6e9f1"),
        selection = color("#364772", "#c3d4ff"),
        ink = color("#858891", "#878d9b"),
        muted = color("#53565e", "#bbc0cb"),
        accent = color("#89a8fd", "#5179da"),
    );
    svg::Handle::from_memory(image.into_bytes())
}

fn choice_border(c: &theme::Colors, selected: bool, hovered: bool) -> Border {
    let color = if selected || hovered {
        c.accent
    } else {
        c.border
    };
    border::rounded(theme::RADIUS_CONTROL)
        .width(if selected { 2 } else { 1 })
        .color(color)
}

pub(super) fn card(t: &Theme) -> container::Style {
    let c = theme::colors(t);
    if t.extended_palette().is_dark {
        theme::card(t).color(mix(c.text, Color::WHITE, 0.7))
    } else {
        theme::card(t).background(c.background)
    }
}

impl App {
    pub(super) fn appearance_choices(&self) -> Element<'static, Message> {
        let theme::Preset { theme, colors: c } = self.preset();
        let dark = theme.extended_palette().is_dark;
        let choice = |name, label: &'static str, preview: &svg::Handle, selected: bool| {
            let image = svg(preview.clone())
                .width(Fill)
                .height(70)
                .content_fit(ContentFit::Fill);
            let image = container(image).padding(2).style(move |_| {
                container::Style::default().border(choice_border(c, selected, false))
            });
            let ring = if selected { c.accent } else { c.muted };
            let mark = container(selected.then(|| Icon::Check.colored(13., c.background)))
                .center(16)
                .style(move |_| container::Style {
                    background: selected.then(|| c.accent.into()),
                    border: border::rounded(8).width(1.5).color(ring),
                    ..Default::default()
                });
            let caption = row![mark, text(label).size(15)].spacing(9).align_y(Center);
            theme::button(column![image, caption].spacing(10))
                .width(Fill)
                .padding(0)
                .style(move |t, status| {
                    let mut style = theme::text_button(t, status);
                    if selected || status == button::Status::Hovered {
                        style.text_color = c.text;
                    }
                    style
                })
                .on_press(Message::Theme(name))
        };
        let choices = row![
            choice(radar_core::store::DEFAULT_THEME, "Dark", &DARK, dark),
            choice(Theme::Light.name(), "Light", &LIGHT, !dark)
        ]
        .spacing(12);
        column![theme::primary_label("Appearance").size(15), choices]
            .spacing(12)
            .into()
    }

    pub(super) fn model_choices(&self) -> Element<'static, Message> {
        let theme::Preset { theme, colors: c } = self.preset();
        let dark = theme.extended_palette().is_dark;
        let active = c.accent.scale_alpha(if dark { 0.04 } else { 0.12 });
        let idle = c.text.scale_alpha(if dark { 0.005 } else { 0.025 });
        let enabled = self.pending_settings.is_none();
        let choices = row(MODELS.iter().map(|model| {
            let selected = self.catalog.settings.model == model.id;
            let (label, fill) = if selected {
                (theme::primary_label(model.name), active)
            } else {
                (text(model.name), idle)
            };
            let content = column![
                model_icon(model, c).size(30).line_height(1.),
                label.size(15)
            ]
            .spacing(4)
            .align_x(Center);
            theme::button(container(content).center_x(Fill).center_y(71))
                .padding(0)
                .style(move |_, status| {
                    let hovered =
                        matches!(status, button::Status::Hovered | button::Status::Pressed);
                    button::Style {
                        background: Some(fill.into()),
                        text_color: c.text,
                        border: choice_border(c, selected, hovered),
                        ..Default::default()
                    }
                })
                .on_press_maybe(enabled.then_some(Message::WelcomeModel(model.id)))
                .into()
        }))
        .spacing(8);
        column![theme::primary_label("Default model").size(15), choices]
            .spacing(12)
            .into()
    }
}
