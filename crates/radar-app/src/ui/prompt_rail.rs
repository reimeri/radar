use super::Message;
use crate::theme;
use iced::{
    Element, Event, Length, Point, Rectangle, Size,
    advanced::{
        Clipboard, Layout, Renderer as _, Shell, Widget, layout, renderer, text,
        widget::{Tree, tree},
    },
    border, mouse, widget,
};
use radar_core::store::{Entry, Session};
use std::{cell::RefCell, sync::Arc};

const PITCH: f32 = 12.;
const INSET: f32 = 8.;
const MIN_TICK: f32 = 7.;
const MAX_TICK: f32 = 30.;
const WIDTH: f32 = INSET + MAX_TICK + INSET;

pub(super) fn rail<'a>(
    session: &'a Session,
    prompts: &'a [usize],
    chat_width: f32,
    chat_top: f32,
) -> Element<'a, Message> {
    Element::new(Rail {
        session,
        prompts,
        chat_width,
        chat_top,
    })
}

struct Rail<'a> {
    session: &'a Session,
    prompts: &'a [usize],
    chat_width: f32,
    chat_top: f32,
}

struct State {
    session: String,
    offset: f64,
    slots: usize,
    pane_height: f32,
    hover_y: Option<f32>,
    pressed: Option<String>,
    preview: RefCell<Option<Preview>>,
}

impl State {
    fn hover(&self, cursor: mouse::Cursor, bounds: Rectangle) -> Option<f32> {
        let y = cursor.position_in(bounds)?.y;
        (((y / PITCH) as usize) < self.slots).then_some(y)
    }
}

struct Preview {
    source: Arc<Entry>,
    paragraph: text::paragraph::Plain<<iced::Renderer as text::Renderer>::Paragraph>,
    size: Size,
}

impl Preview {
    fn new(source: Arc<Entry>, renderer: &iced::Renderer) -> Self {
        let mut chars = source.text.chars();
        let mut label: String = chars
            .by_ref()
            .take(90)
            .map(|c| if c.is_whitespace() { ' ' } else { c })
            .collect();
        if chars.next().is_some() {
            label.push('…');
        }
        if label.trim().is_empty() {
            label = "Attachment message".into();
        }
        let mut paragraph = Default::default();
        let size = widget::text::layout::<iced::Renderer>(
            &mut paragraph,
            renderer,
            &layout::Limits::new(Size::ZERO, Size::new(270., f32::INFINITY)),
            &label,
            widget::text::Format {
                size: Some(13.into()),
                wrapping: text::Wrapping::WordOrGlyph,
                ..Default::default()
            },
        )
        .size();
        Self {
            source,
            paragraph,
            size,
        }
    }
}

fn tick_length(distance: f32) -> f32 {
    let t = (1. - distance / (3. * PITCH)).clamp(0., 1.);
    MIN_TICK + (MAX_TICK - MIN_TICK) * t * t * (3. - 2. * t)
}

impl Widget<Message, iced::Theme, iced::Renderer> for Rail<'_> {
    fn tag(&self) -> tree::Tag {
        tree::Tag::of::<State>()
    }

    fn state(&self) -> tree::State {
        tree::State::new(State {
            session: self.session.id.clone(),
            offset: 0.,
            slots: 0,
            pane_height: 0.,
            hover_y: None,
            pressed: None,
            preview: RefCell::default(),
        })
    }

    fn diff(&self, tree: &mut Tree) {
        if tree.state.downcast_ref::<State>().session != self.session.id {
            tree.state = self.state();
        }
    }

    fn size(&self) -> Size<Length> {
        Size::new(Length::Fill, Length::Fill)
    }

    fn layout(
        &mut self,
        tree: &mut Tree,
        _: &iced::Renderer,
        limits: &layout::Limits,
    ) -> layout::Node {
        let pane = limits.max();
        let state = tree.state.downcast_mut::<State>();
        state.pane_height = (pane.height - 2. * self.chat_top).max(0.);
        state.slots = if (pane.width - self.chat_width) * 0.5 < WIDTH {
            0
        } else {
            self.prompts
                .len()
                .min(((state.pane_height - 2. * INSET) / PITCH) as usize)
        };
        state.offset = state.offset.min((self.prompts.len() - state.slots) as f64);
        let height = state.slots as f32 * PITCH;
        layout::Node::new(Size::new(WIDTH, height))
            .move_to(Point::new(0., (pane.height - height) * 0.5))
    }

    fn update(
        &mut self,
        tree: &mut Tree,
        event: &Event,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        _: &iced::Renderer,
        _: &mut dyn Clipboard,
        shell: &mut Shell<'_, Message>,
        _: &Rectangle,
    ) {
        let state = tree.state.downcast_mut::<State>();
        let y = state.hover(cursor, layout.bounds());
        if state.hover_y != y {
            state.hover_y = y;
            shell.request_redraw();
        }
        let target = || {
            y.map(|y| {
                &self.session.entries[self.prompts[state.offset as usize + (y / PITCH) as usize]].id
            })
        };
        match event {
            Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)) if y.is_some() => {
                state.pressed = target().cloned();
                shell.capture_event();
            }
            Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)) => {
                if let Some(pressed) = state.pressed.take() {
                    if Some(&pressed) == target() {
                        shell.publish(Message::JumpToPrompt(pressed));
                    }
                    shell.capture_event();
                }
            }
            Event::Mouse(mouse::Event::WheelScrolled { delta }) if y.is_some() => {
                let max = self.prompts.len() - state.slots;
                if max > 0 {
                    let rows = match delta {
                        mouse::ScrollDelta::Lines { y, .. } => *y * 3.,
                        mouse::ScrollDelta::Pixels { y, .. } => *y / PITCH,
                    };
                    let next = (state.offset - f64::from(rows)).clamp(0., max as f64);
                    if next as usize != state.offset as usize {
                        shell.request_redraw();
                    }
                    state.offset = next;
                    shell.capture_event();
                }
            }
            _ => {}
        }
    }

    fn mouse_interaction(
        &self,
        _: &Tree,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        _: &Rectangle,
        _: &iced::Renderer,
    ) -> mouse::Interaction {
        if cursor.is_over(layout.bounds()) {
            mouse::Interaction::Pointer
        } else {
            mouse::Interaction::None
        }
    }

    fn draw(
        &self,
        tree: &Tree,
        renderer: &mut iced::Renderer,
        theme: &iced::Theme,
        style: &renderer::Style,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
    ) {
        let bounds = layout.bounds();
        let state = tree.state.downcast_ref::<State>();
        let colors = theme::colors(theme);
        let hover = state.hover(cursor, bounds);
        let selected = hover.map(|y| (y / PITCH) as usize);
        for slot in 0..state.slots {
            let center = (slot as f32 + 0.5) * PITCH;
            let width = hover.map_or(MIN_TICK, |y| tick_length((center - y).abs()));
            renderer.fill_quad(
                renderer::Quad {
                    bounds: Rectangle {
                        x: bounds.x + INSET,
                        y: bounds.y + center - 1.,
                        width,
                        height: 2.,
                    },
                    ..Default::default()
                },
                if Some(slot) == selected {
                    colors.text
                } else {
                    colors.muted.scale_alpha(0.58)
                },
            );
        }
        if let Some(slot) = selected {
            let index = self.prompts[state.offset as usize + slot];
            let mut cached = state.preview.borrow_mut();
            let entry = &self.session.entries[index];
            if !cached
                .as_ref()
                .is_some_and(|p| std::ptr::eq(&*p.source, entry))
            {
                *cached = Some(Preview::new(self.session.entries.shared(index), renderer));
            }
            let preview = cached.as_ref().unwrap();
            let height = (preview.size.height + 2. * INSET).min(state.pane_height);
            let center = bounds.y + (slot as f32 + 0.5) * PITCH;
            let room = (state.pane_height - height) * 0.5;
            let card = Rectangle {
                x: bounds.x + WIDTH,
                y: center.clamp(bounds.center_y() - room, bounds.center_y() + room) - height * 0.5,
                width: preview.size.width + 2. * INSET,
                height,
            };
            renderer.fill_quad(
                renderer::Quad {
                    bounds: card,
                    border: border::rounded(theme::RADIUS_CONTROL)
                        .width(theme::BORDER_WIDTH)
                        .color(colors.border),
                    ..Default::default()
                },
                colors.popover,
            );
            if let Some(clip) = card.intersection(viewport) {
                widget::text::draw(
                    renderer,
                    style,
                    Rectangle::new(Point::new(card.x + INSET, card.y + INSET), preview.size),
                    preview.paragraph.raw(),
                    widget::text::Style {
                        color: Some(colors.text),
                    },
                    &clip,
                );
            }
        }
    }
}
