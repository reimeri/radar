use super::{App, ContextMenu, Message, RAIL_WIDTH, panels::caption};
use crate::{ellipsized_text::ellipsized_text, icons::Icon, scrollbar, theme};
use iced::{
    Center, Element, Fill, Padding, Task, border, keyboard,
    theme::Base,
    widget::{button, column, container, mouse_area, opaque, pin, row, rule, space, stack, themer},
};

const MENU: &str = "theme-picker";

pub(super) fn reveal(index: usize) -> Task<Message> {
    scrollbar::reveal(MENU, theme::PRESETS[index].theme.name())
}

fn swatches(preset: &theme::Preset) -> Element<'static, Message> {
    let palette = preset.theme.palette();
    let mut dots = stack![space().width(36).height(16)];
    for (i, color) in [palette.background, palette.text, palette.primary]
        .into_iter()
        .enumerate()
    {
        let dot = container(space())
            .width(16)
            .height(16)
            .style(move |t| container::Style {
                background: Some(color.into()),
                border: border::rounded(8).width(1).color(theme::colors(t).border),
                ..Default::default()
            });
        dots = dots.push(pin(dot).x(i as f32 * 10.));
    }
    dots.into()
}

impl App {
    pub(super) fn theme_button(&self) -> Element<'static, Message> {
        let saved = theme::preset(&self.catalog.settings.theme);
        let label = row![
            swatches(saved),
            ellipsized_text(saved.theme.name(), 13., None),
            Icon::ChevronDown.view(14.)
        ]
        .spacing(7)
        .align_y(Center);
        theme::button(label)
            .padding([7, 9])
            .width((self.panel_width() - 112.).clamp(120., 236.))
            .style(theme::picker_button)
            .on_press(Message::ShowThemes)
            .into()
    }

    pub(super) fn theme_picker_key(
        &mut self,
        cursor: Option<usize>,
        key: keyboard::Key,
        modifiers: keyboard::Modifiers,
        repeat: bool,
    ) -> Task<Message> {
        use keyboard::{
            Key::Named,
            key::Named::{ArrowDown, ArrowUp, Enter, Escape},
        };
        let index = cursor.unwrap_or_else(|| theme::preset_index(&self.catalog.settings.theme));
        match key {
            Named(Escape) => self.context_menu = None,
            Named(ArrowDown | ArrowUp) if modifiers.is_empty() => {
                let next = if key == Named(ArrowDown) {
                    (index + 1).min(theme::PRESETS.len() - 1)
                } else {
                    index.saturating_sub(1)
                };
                self.context_menu = Some(ContextMenu::Themes(Some(next)));
                return reveal(next);
            }
            Named(Enter) if modifiers.is_empty() && !repeat => {
                return self.update_inner(Message::Theme(theme::PRESETS[index].theme.name()));
            }
            _ => {}
        }
        Task::none()
    }

    pub(super) fn theme_picker(&self, cursor: Option<usize>) -> Element<'static, Message> {
        let saved = theme::preset(&self.catalog.settings.theme);
        let mut rows = column![];
        for (dark, icon, title) in [(true, Icon::Moon, "DARK"), (false, Icon::Sun, "LIGHT")] {
            let mut heading = column![];
            if !dark {
                heading = heading.push(rule::horizontal(1));
            }
            let label = row![icon.colored(14., saved.colors.muted), caption(title)]
                .spacing(6)
                .align_y(Center)
                .width(Fill)
                .padding([7, 9]);
            let mut heading = mouse_area(heading.push(label));
            if cursor.is_some() {
                heading = heading.on_move(|_| Message::PreviewTheme(None));
            }
            rows = rows.push(heading);
            for (index, preset) in theme::PRESETS
                .iter()
                .enumerate()
                .filter(|(_, p)| p.theme.extended_palette().is_dark == dark)
            {
                let name = preset.theme.name();
                let active = cursor == Some(index);
                let mut label = row![swatches(preset), ellipsized_text(name, 13., None)]
                    .spacing(10)
                    .align_y(Center);
                if preset.theme == saved.theme {
                    label = label.push(Icon::Check.colored(16., saved.colors.accent));
                }
                let choice = theme::button(label)
                    .width(Fill)
                    .padding([6, 9])
                    .style(move |t, _| {
                        let c = theme::colors(t);
                        button::Style {
                            background: active.then(|| c.menu_highlight.color.into()),
                            text_color: if active {
                                c.menu_highlight.text
                            } else {
                                c.text
                            },
                            border: border::rounded(theme::RADIUS_CONTROL),
                            ..Default::default()
                        }
                    })
                    .on_press(Message::Theme(name));
                let mut area = mouse_area(choice);
                if !active {
                    area = area.on_move(move |_| Message::PreviewTheme(Some(index)));
                }
                rows = rows.push(container(area).id(name));
            }
        }
        let rows = mouse_area(rows).on_exit(Message::PreviewTheme(None));
        let menu = container(scrollbar::scroll(rows).id(MENU))
            .width((self.panel_width() - 24.).clamp(250., 296.))
            .padding(Padding::new(6.).right(2))
            .style(|t| container::Style {
                shadow: iced::Shadow {
                    color: iced::Color::BLACK.scale_alpha(0.25),
                    offset: iced::Vector::new(0., 4.),
                    blur_radius: 18.,
                },
                ..theme::card(t)
            });
        let menu = themer(Some(saved.theme.clone()), menu).text_color(|t| theme::colors(t).text);
        container(opaque(
            mouse_area(menu).on_exit(Message::PreviewTheme(None)),
        ))
        .align_right(Fill)
        .center_y(Fill)
        .padding(Padding::new(10.).right(RAIL_WIDTH + 12.))
        .into()
    }
}
