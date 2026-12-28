use iced::theme::{
    Base,
    palette::{Pair, mix},
};
use iced::{
    Color, Degrees, Element, Theme, color, gradient,
    widget::{
        self, button as button_widget, container, markdown, overlay::menu,
        pick_list as pick_list_widget, text_editor, text_input, toggler,
    },
};
use radar_core::store::DEFAULT_THEME;
use std::{collections::HashMap, sync::LazyLock};

pub const SCRIM: Color = Color::from_rgba(0., 0., 0., 0.65);
pub const IMAGE_TEXT: Color = Color::WHITE;
const MOONFLY_BUTTON_IDLE: Color = Color::from_rgb8(0xA5, 0xA5, 0xA5);
const MOONFLY_BUTTON_HOVER: Color = Color::from_rgb8(0xBD, 0xBD, 0xBD);

pub const RADIUS_SMALL: f32 = 4.;
pub const RADIUS_CONTROL: f32 = 8.;
pub const RADIUS_SURFACE: f32 = 12.;
pub const BORDER_WIDTH: f32 = 1.;
pub const SESSION_WAVE_ALPHA: f32 = 0.18;
const BADGE_ALPHA: f32 = 0.18;
pub const SCROLLBAR_WIDTH: f32 = 5.;
pub const SCROLLBAR_GAP: f32 = 2.;
pub const SCROLLBAR_EDGE_INSET: f32 = 2.;
pub const CHAT_SCROLLBAR_VERTICAL_INSET: f32 = 4.;
pub const SCROLLBAR_THUMB_WIDTH: f32 = 3.;
pub const SCROLLBAR_ALPHA: f32 = 0.25;
pub const SCROLLBAR_ACTIVE_ALPHA: f32 = 0.4;

#[derive(Clone, Copy)]
struct TonalPalette {
    active: (Color, Color, Color),
    hovered: (Color, Color, Color),
    pressed: (Color, Color, Color),
}

impl TonalPalette {
    fn new(panel: Color, border: Color, tint: Color) -> Self {
        let tinted = |wash, line| {
            let fill = mix(panel, tint, wash);
            (fill, mix(border, tint, line), contrasting_ink(tint, fill))
        };
        Self {
            active: tinted(0.08, 0.26),
            hovered: tinted(0.14, 0.48),
            pressed: tinted(0.20, 0.64),
        }
    }
}

pub struct Colors {
    pub background: Color,
    pub text: Color,
    pub success: Color,
    pub danger: Color,
    pub warning: Color,
    pub muted: Color,
    button_idle: Color,
    button_hover: Color,
    pub panel: Color,
    pub panel_inset: Color,
    pub border: Color,
    pub accent: Color,
    pub secondary: Color,
    pub secondary_hover: Color,
    pub popover: Color,
    pub menu_highlight: Pair,
    pub search: Color,
    pub error_surface: Color,
    pub selection: Color,
    pub code: Color,
    primary_tonal: TonalPalette,
    danger_tonal: TonalPalette,
}

pub fn contrasting_ink(ink: Color, surface: Color) -> Color {
    with_contrast(ink, surface, 4.5)
}

pub fn badge_colors(base: Color, ink: Color) -> Pair {
    let color = mix(base, ink, BADGE_ALPHA);
    Pair {
        color,
        text: contrasting_ink(ink, color),
    }
}

fn with_contrast(color: Color, surface: Color, minimum: f32) -> Color {
    if color.relative_contrast(surface) >= minimum {
        return color;
    }
    let target =
        if surface.relative_contrast(Color::BLACK) > surface.relative_contrast(Color::WHITE) {
            Color::BLACK
        } else {
            Color::WHITE
        };
    for step in 1..=20 {
        let candidate = mix(color, target, step as f32 / 20.);
        if candidate.relative_contrast(surface) >= minimum {
            return candidate;
        }
    }
    target
}

impl Colors {
    fn from_iced(theme: &Theme) -> Self {
        let p = theme.palette();
        let bg = theme.extended_palette().background;
        let ink = |color| contrasting_ink(color, bg.weak.color);
        let muted = ink(mix(p.text, p.background, 0.26));
        let (button_idle, button_hover) = if matches!(theme, Theme::Moonfly) {
            (MOONFLY_BUTTON_IDLE, MOONFLY_BUTTON_HOVER)
        } else {
            (muted, bg.base.text)
        };
        let highlight = with_contrast(mix(bg.strong.color, p.primary, 0.18), bg.weaker.color, 3.);
        let danger = ink(p.danger);
        let accent = ink(p.primary);
        let panel = bg.weaker.color;
        let border = bg.strong.color;
        Self {
            background: p.background,
            text: bg.base.text,
            success: ink(p.success),
            danger,
            warning: ink(p.warning),
            accent,
            muted,
            button_idle,
            button_hover,
            panel,
            panel_inset: bg.weakest.color,
            border,
            secondary: bg.weak.color,
            secondary_hover: contrasting_ink(bg.strong.color, button_hover),
            popover: bg.weaker.color,
            menu_highlight: Pair {
                color: highlight,
                text: contrasting_ink(bg.base.text, highlight),
            },
            search: bg.weak.color,
            error_surface: mix(p.background, p.danger, 0.12),
            selection: p.primary.scale_alpha(0.35),
            code: bg.weak.color,
            primary_tonal: TonalPalette::new(panel, border, accent),
            danger_tonal: TonalPalette::new(panel, border, danger),
        }
    }
}

pub struct Preset {
    pub theme: Theme,
    pub colors: Colors,
}
pub static PRESETS: LazyLock<Vec<Preset>> = LazyLock::new(|| {
    let mut themes: Vec<_> = Theme::ALL.iter().collect();
    themes.sort_by_key(|t| {
        (
            !t.extended_palette().is_dark,
            t.name() != DEFAULT_THEME,
            t.name(),
        )
    });
    themes
        .into_iter()
        .map(|theme| Preset {
            theme: theme.clone(),
            colors: Colors::from_iced(theme),
        })
        .collect()
});
static PRESET_INDEX: LazyLock<HashMap<String, usize>> = LazyLock::new(|| {
    PRESETS
        .iter()
        .enumerate()
        .map(|(i, p)| (p.theme.name().to_owned(), i))
        .collect()
});
static DEFAULT_PRESET_INDEX: LazyLock<usize> = LazyLock::new(|| {
    *PRESET_INDEX
        .get(DEFAULT_THEME)
        .expect("default theme must be shipped")
});

pub fn preset_index(name: &str) -> usize {
    PRESET_INDEX
        .get(name)
        .copied()
        .unwrap_or(*DEFAULT_PRESET_INDEX)
}

pub fn preset(name: &str) -> &'static Preset {
    &PRESETS[preset_index(name)]
}

pub fn colors(theme: &Theme) -> &'static Colors {
    &preset(theme.name()).colors
}
pub fn muted(theme: &Theme) -> widget::text::Style {
    widget::text::Style {
        color: Some(colors(theme).muted),
    }
}

#[cfg(test)]
pub fn app() -> Theme {
    preset(DEFAULT_THEME).theme.clone()
}

#[cfg(test)]
pub fn default_colors() -> &'static Colors {
    &preset(DEFAULT_THEME).colors
}

pub fn button<'a, Message: 'a>(
    content: impl Into<Element<'a, Message>>,
) -> widget::Button<'a, Message> {
    widget::button(content).style(secondary)
}

pub fn action<'a, Message: 'a>(label: impl Into<widget::Text<'a>>) -> widget::Button<'a, Message> {
    button(label.into().size(14)).padding([8, 16])
}

pub fn primary_label<'a>(label: impl widget::text::IntoFragment<'a>) -> widget::Text<'a> {
    widget::text(label).font(iced::Font {
        weight: iced::font::Weight::Bold,
        ..iced::Font::DEFAULT
    })
}

pub fn primary_action<'a, Message: 'a>(label: &'a str) -> widget::Button<'a, Message> {
    action(label).style(primary)
}

pub fn cancel<'a, Message: 'a>(label: &'a str) -> widget::Button<'a, Message> {
    action(label).style(text_button)
}

pub fn primary(theme: &Theme, status: button_widget::Status) -> button_widget::Style {
    let c = colors(theme);
    tonal_button(c, c.primary_tonal, status)
}

pub fn danger(theme: &Theme, status: button_widget::Status) -> button_widget::Style {
    let c = colors(theme);
    tonal_button(c, c.danger_tonal, status)
}

fn tonal_button(
    c: &Colors,
    palette: TonalPalette,
    status: button_widget::Status,
) -> button_widget::Style {
    use button_widget::Status;

    let (fill, edge, ink) = match status {
        Status::Active => palette.active,
        Status::Hovered => palette.hovered,
        Status::Pressed => palette.pressed,
        Status::Disabled => (c.panel, c.border, c.muted),
    };
    button_widget::Style {
        background: Some(fill.into()),
        text_color: ink,
        border: iced::border::rounded(RADIUS_CONTROL)
            .width(BORDER_WIDTH)
            .color(edge),
        ..Default::default()
    }
}

pub fn text_button(theme: &Theme, status: button_widget::Status) -> button_widget::Style {
    let mut style = button_widget::text(theme, status);
    style.text_color = match status {
        button_widget::Status::Active => colors(theme).button_idle,
        button_widget::Status::Hovered | button_widget::Status::Pressed => {
            colors(theme).button_hover
        }
        button_widget::Status::Disabled => style.text_color,
    };
    style.border.radius = RADIUS_CONTROL.into();
    style
}

pub fn completion_item(
    theme: &Theme,
    status: button_widget::Status,
    selected: bool,
) -> button_widget::Style {
    let mut style = text_button(theme, status);
    if selected {
        style.text_color = colors(theme).accent;
    }
    style
}

pub fn danger_text(theme: &Theme, status: button_widget::Status) -> button_widget::Style {
    let mut style = text_button(theme, status);
    if !matches!(status, button_widget::Status::Disabled) {
        style.text_color =
            colors(theme)
                .danger
                .scale_alpha(if matches!(status, button_widget::Status::Hovered) {
                    1.
                } else {
                    0.8
                });
    }
    style
}

pub fn menu_button(
    theme: &Theme,
    status: button_widget::Status,
    selected: bool,
) -> button_widget::Style {
    let c = colors(theme);
    let mut style = text_button(theme, status);
    if matches!(
        status,
        button_widget::Status::Hovered | button_widget::Status::Pressed
    ) {
        style.background = Some(c.secondary_hover.into());
    } else if selected {
        style.background = Some(c.secondary.into());
    }
    style
}

pub fn input(theme: &Theme, status: text_input::Status) -> text_input::Style {
    let mut style = text_input::default(theme, status);
    style.border.radius = RADIUS_CONTROL.into();
    style
}

pub fn validated_input(invalid: bool) -> impl Fn(&Theme, text_input::Status) -> text_input::Style {
    move |theme, status| {
        let mut style = input(theme, status);
        if invalid {
            style.border.color = colors(theme).danger;
        }
        style
    }
}

pub fn palette_input(theme: &Theme, status: text_input::Status) -> text_input::Style {
    text_input::Style {
        background: Color::TRANSPARENT.into(),
        border: Default::default(),
        value: colors(theme).text,
        ..input(theme, status)
    }
}

pub fn palette_row(
    theme: &Theme,
    status: button_widget::Status,
    selected: bool,
) -> button_widget::Style {
    if selected {
        primary(theme, status)
    } else {
        menu_button(theme, status, false)
    }
}

pub fn palette_action(theme: &Theme, status: button_widget::Status) -> button_widget::Style {
    button_widget::Style {
        border: iced::border::rounded(RADIUS_CONTROL),
        ..button_widget::primary(theme, status)
    }
}

pub fn keycap(theme: &Theme) -> container::Style {
    let c = colors(theme);
    container::Style {
        background: Some(c.text.scale_alpha(0.04).into()),
        border: iced::border::rounded(RADIUS_SMALL)
            .width(BORDER_WIDTH)
            .color(c.text.scale_alpha(0.08)),
        ..Default::default()
    }
}

pub fn palette_footer(theme: &Theme) -> container::Style {
    container::Style {
        background: Some(colors(theme).secondary.into()),
        border: iced::border::rounded(iced::border::bottom(RADIUS_SURFACE - BORDER_WIDTH)),
        ..Default::default()
    }
}

pub fn search_input(theme: &Theme, status: text_input::Status) -> text_input::Style {
    let c = colors(theme);
    let mut style = input(theme, status);
    style.background = c.search.into();
    style.placeholder = c.muted;
    style
}

pub fn editor(theme: &Theme, status: text_editor::Status) -> text_editor::Style {
    let mut style = text_editor::default(theme, status);
    style.border.radius = RADIUS_SURFACE.into();
    style
}

pub fn dropdown<'a, T, L, V, Message>(
    options: L,
    selected: Option<V>,
    on_selected: impl Fn(T) -> Message + 'a,
) -> widget::PickList<'a, T, L, V, Message>
where
    T: ToString + PartialEq + Clone + 'a,
    L: std::borrow::Borrow<[T]> + 'a,
    V: std::borrow::Borrow<T> + 'a,
    Message: Clone,
{
    widget::pick_list(options, selected, on_selected)
        .text_size(13)
        .padding([7, 9])
        .handle(pick_list_widget::Handle::Arrow {
            size: Some(9.into()),
        })
        .style(pick_list)
        .menu_style(pick_list_menu)
        .width(iced::Fill)
}

fn pick_list(theme: &Theme, status: pick_list_widget::Status) -> pick_list_widget::Style {
    let c = colors(theme);
    pick_list_widget::Style {
        text_color: c.text,
        placeholder_color: c.muted,
        handle_color: c.muted,
        background: c.secondary.into(),
        border: picker_border(c, matches!(status, pick_list_widget::Status::Active)),
    }
}

fn picker_border(c: &Colors, idle: bool) -> iced::Border {
    iced::border::rounded(RADIUS_CONTROL)
        .width(BORDER_WIDTH)
        .color(if idle { c.border } else { c.accent })
}

pub fn picker_button(theme: &Theme, status: button_widget::Status) -> button_widget::Style {
    let c = colors(theme);
    button_widget::Style {
        background: Some(c.secondary.into()),
        text_color: c.text,
        border: picker_border(c, status == button_widget::Status::Active),
        ..Default::default()
    }
}

pub fn pick_list_menu(theme: &Theme) -> menu::Style {
    let c = colors(theme);
    let mut style = menu::default(theme);
    style.background = c.popover.into();
    style.text_color = c.text;
    style.selected_background = c.menu_highlight.color.into();
    style.selected_text_color = c.menu_highlight.text;
    style.border = iced::border::rounded(RADIUS_CONTROL)
        .color(c.border)
        .width(BORDER_WIDTH);
    style
}

pub fn switch<'a, Message>(on: bool) -> widget::Toggler<'a, Message> {
    widget::toggler(on)
        .size(18)
        .text_size(14)
        .style(|theme, status| {
            let c = colors(theme);
            let mut style = toggler::default(theme, status);
            match status {
                toggler::Status::Active { is_toggled }
                | toggler::Status::Hovered { is_toggled } => {
                    style.background = if is_toggled { c.accent } else { c.border }.into();
                    style.foreground = if is_toggled { c.background } else { c.text }.into();
                    if matches!(status, toggler::Status::Hovered { .. }) {
                        style.background_border_width = BORDER_WIDTH;
                        style.background_border_color = c.muted;
                    }
                }
                toggler::Status::Disabled { .. } => {}
            }
            style.padding_ratio = 0.14;
            style
        })
}

pub fn markdown_style(theme: &Theme) -> markdown::Style {
    let c = colors(theme);
    let mut style = markdown::Style::from_palette(theme.palette());
    style.inline_code_highlight.background = c.code.into();
    style.inline_code_highlight.border.radius = RADIUS_SMALL.into();
    style.inline_code_color = c.text;
    style.link_color = c.accent;
    style
}

pub fn code_block(theme: &Theme) -> container::Style {
    let c = colors(theme);
    let mut style = container::background(c.code).color(c.text);
    style.border.radius = RADIUS_SURFACE.into();
    style
}

pub fn questionnaire(theme: &Theme) -> container::Style {
    container::Style {
        background: Some(colors(theme).panel.into()),
        border: iced::border::rounded(RADIUS_SURFACE),
        ..Default::default()
    }
}

pub fn transparent_editor(theme: &Theme, status: text_editor::Status) -> text_editor::Style {
    text_editor::Style {
        background: Color::TRANSPARENT.into(),
        border: Default::default(),
        ..editor(theme, status)
    }
}

pub fn answer_row(theme: &Theme, focused: bool) -> container::Style {
    container::Style {
        border: if focused {
            editor(theme, text_editor::Status::Focused { is_hovered: false }).border
        } else {
            Default::default()
        },
        ..Default::default()
    }
}

pub fn option_button(
    theme: &Theme,
    status: button_widget::Status,
    selected: bool,
) -> button_widget::Style {
    let c = colors(theme);
    let mut style = text_button(theme, status);
    style.background = Some(
        if matches!(
            status,
            button_widget::Status::Hovered | button_widget::Status::Pressed
        ) {
            c.secondary_hover
        } else if selected {
            c.secondary
        } else {
            c.background
        }
        .into(),
    );
    style
}

pub fn footer_surface(theme: &Theme) -> container::Style {
    container::Style {
        background: Some(colors(theme).popover.into()),
        border: iced::Border {
            radius: RADIUS_SURFACE.into(),
            ..Default::default()
        },
        ..Default::default()
    }
}

pub fn secondary(theme: &Theme, status: button_widget::Status) -> button_widget::Style {
    let c = colors(theme);
    let mut style = text_button(theme, status);
    style.background = Some(
        match status {
            button_widget::Status::Hovered => c.secondary_hover,
            button_widget::Status::Disabled => c.panel,
            button_widget::Status::Active | button_widget::Status::Pressed => c.secondary,
        }
        .into(),
    );
    if matches!(status, button_widget::Status::Disabled) {
        style.text_color = c.muted;
    }
    style
}

pub fn prompt_fade(theme: &Theme) -> container::Style {
    let panel = colors(theme).panel;
    let midpoint = if theme.extended_palette().is_dark {
        0.8
    } else {
        0.4
    };
    container::background(
        gradient::Linear::new(Degrees(180.))
            .add_stop(0., panel.scale_alpha(0.))
            .add_stop(0.5, panel.scale_alpha(midpoint))
            .add_stop(1., panel.scale_alpha(0.98)),
    )
}

pub fn prompt_divider(theme: &Theme, angle: f32) -> container::Style {
    let c = colors(theme);
    let line = mix(c.border, c.text, 0.06);
    container::background(
        gradient::Linear::new(Degrees(angle))
            .add_stop(0., line.scale_alpha(0.15))
            .add_stop(1., line),
    )
}

pub fn prompt_disclosure(theme: &Theme, status: button_widget::Status) -> button_widget::Style {
    let c = colors(theme);
    let mut style = text_button(theme, status);
    style.text_color = match status {
        button_widget::Status::Hovered | button_widget::Status::Pressed => c.accent,
        button_widget::Status::Active if theme.extended_palette().is_dark => {
            mix(c.text, Color::WHITE, 0.45)
        }
        _ => c.text,
    };
    style
}

pub fn composer_action(theme: &Theme, status: button_widget::Status) -> button_widget::Style {
    let c = colors(theme);
    let mut style = secondary(theme, status);
    style.border = style.border.width(BORDER_WIDTH).color(c.border);
    style.text_color = if matches!(status, button_widget::Status::Disabled) {
        c.text.scale_alpha(0.4)
    } else {
        c.text
    };
    style
}

pub fn panel_secondary(theme: &Theme, status: button_widget::Status) -> button_widget::Style {
    let mut style = secondary(theme, status);
    if matches!(status, button_widget::Status::Disabled) {
        style.border = style.border.width(BORDER_WIDTH).color(colors(theme).border);
    }
    style
}

pub fn panel(theme: &Theme) -> container::Style {
    container::Style {
        background: Some(colors(theme).panel.into()),
        ..Default::default()
    }
}
pub fn attachment_button(theme: &Theme, status: button_widget::Status) -> button_widget::Style {
    let c = colors(theme);
    button_widget::Style {
        background: Some(c.panel.into()),
        text_color: theme.palette().text,
        border: iced::Border {
            color: if matches!(
                status,
                button_widget::Status::Hovered | button_widget::Status::Pressed
            ) {
                c.accent
            } else {
                c.border
            },
            width: BORDER_WIDTH,
            radius: RADIUS_SURFACE.into(),
        },
        ..Default::default()
    }
}
pub fn attachment_remove(theme: &Theme, status: button_widget::Status) -> button_widget::Style {
    let mut style = attachment_button(theme, status);
    style.border.radius = RADIUS_CONTROL.into();
    style
}

pub fn card(theme: &Theme) -> container::Style {
    let c = colors(theme);
    container::Style {
        background: Some(c.panel.into()),
        border: iced::Border {
            color: c.border,
            width: BORDER_WIDTH,
            radius: RADIUS_SURFACE.into(),
        },
        ..Default::default()
    }
}

pub fn panel_card(theme: &Theme) -> container::Style {
    container::Style {
        background: Some(colors(theme).panel_inset.into()),
        ..card(theme)
    }
}

pub fn panel_card_button(theme: &Theme, status: button_widget::Status) -> button_widget::Style {
    let surface = panel_card(theme);
    button_widget::Style {
        background: if matches!(
            status,
            button_widget::Status::Hovered | button_widget::Status::Pressed
        ) {
            Some(colors(theme).secondary.into())
        } else {
            surface.background
        },
        border: surface.border,
        text_color: colors(theme).text,
        ..Default::default()
    }
}

const PROJECT_COLORS: [(Color, Color); 8] = [
    (color!(197, 193, 112), color!(161, 155, 8)),
    (color!(137, 190, 146), color!(16, 163, 74)),
    (color!(118, 188, 194), color!(0, 155, 173)),
    (color!(139, 170, 221), color!(48, 115, 223)),
    (color!(184, 151, 217), color!(146, 77, 215)),
    (color!(216, 145, 177), color!(213, 61, 132)),
    (color!(221, 158, 122), color!(223, 89, 35)),
    (color!(199, 181, 137), color!(207, 141, 16)),
];

pub fn project_badge(hash: u64) -> impl Fn(&Theme) -> container::Style {
    let (dark, light) = PROJECT_COLORS[(hash % PROJECT_COLORS.len() as u64) as usize];
    move |theme| {
        let (tint, alpha) = if theme.extended_palette().is_dark {
            (dark, BADGE_ALPHA)
        } else {
            (light, 0.36)
        };
        let surface = mix(colors(theme).panel, tint, alpha);
        container::background(tint.scale_alpha(alpha))
            .color(contrasting_ink(tint, surface))
            .border(iced::border::rounded(RADIUS_SMALL))
    }
}

pub fn tool_code(theme: &Theme) -> container::Style {
    container::Style {
        background: Some(colors(theme).background.into()),
        border: iced::border::rounded(RADIUS_SMALL),
        ..Default::default()
    }
}
