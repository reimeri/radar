use iced::{
    Element, Event, Length, Rectangle, Size, Vector,
    advanced::{
        Clipboard, Layout, Shell, Widget, layout, overlay, renderer,
        widget::{Operation, Tree, tree},
    },
    mouse,
    widget::{container, space, text, tooltip},
};

use crate::theme;

pub const GAP: f32 = 4.;
pub const AGE_SIZE: f32 = 10.;
pub const UNDO_SIZE: f32 = 16.;
pub const HEIGHT: f32 = 18.;
pub const PADDING: f32 = 6.;

pub fn slot<'a, Message: 'a>(width: f32) -> Element<'a, Message> {
    space().width(width).height(HEIGHT).into()
}

pub fn control<'a, Message: Clone + 'a>(
    label: impl Into<Element<'a, Message>>,
    on_press: Message,
    tip: &'static str,
) -> Element<'a, Message> {
    let button = theme::button(label)
        .padding(0)
        .on_press(on_press)
        .style(theme::text_button);
    tooltip(button, text(tip).size(12), tooltip::Position::Top)
        .style(theme::footer_surface)
        .into()
}

pub fn age<'a, Message: 'a>(value: String) -> Element<'a, Message> {
    text(value).size(AGE_SIZE).style(theme::muted).into()
}

pub fn row<'a, Message: Clone + 'a>(
    content: impl Into<Element<'a, Message>>,
    resting: impl Into<Element<'a, Message>>,
    action: impl Into<Element<'a, Message>>,
) -> Element<'a, Message> {
    let resting = container(resting)
        .align_right(Length::Fill)
        .center_y(HEIGHT);
    let action = container(action).align_right(Length::Fill).center_y(HEIGHT);
    Element::new(SessionAction {
        content: content.into(),
        resting: resting.into(),
        action: action.into(),
    })
}

struct SessionAction<'a, Message> {
    content: Element<'a, Message>,
    resting: Element<'a, Message>,
    action: Element<'a, Message>,
}

impl<Message> Widget<Message, iced::Theme, iced::Renderer> for SessionAction<'_, Message> {
    fn tag(&self) -> tree::Tag {
        tree::Tag::of::<bool>()
    }
    fn state(&self) -> tree::State {
        tree::State::new(false)
    }
    fn children(&self) -> Vec<Tree> {
        [&self.content, &self.resting, &self.action]
            .map(Tree::new)
            .into()
    }
    fn diff(&self, tree: &mut Tree) {
        tree.diff_children(&[&self.content, &self.resting, &self.action]);
    }
    fn size(&self) -> Size<Length> {
        self.content.as_widget().size()
    }
    fn layout(
        &mut self,
        tree: &mut Tree,
        renderer: &iced::Renderer,
        limits: &layout::Limits,
    ) -> layout::Node {
        let content = self
            .content
            .as_widget_mut()
            .layout(&mut tree.children[0], renderer, limits);
        let size = content.size();
        let position = iced::Point::new(PADDING, size.height - PADDING - HEIGHT);
        let slot_limits = layout::Limits::new(
            Size::ZERO,
            Size::new((size.width - 2. * PADDING).max(0.), HEIGHT),
        );
        let resting = self
            .resting
            .as_widget_mut()
            .layout(&mut tree.children[1], renderer, &slot_limits)
            .move_to(position);
        let action = self
            .action
            .as_widget_mut()
            .layout(&mut tree.children[2], renderer, &slot_limits)
            .move_to(position);
        layout::Node::with_children(size, vec![content, resting, action])
    }
    fn operate(
        &mut self,
        tree: &mut Tree,
        layout: Layout<'_>,
        renderer: &iced::Renderer,
        operation: &mut dyn Operation,
    ) {
        for ((element, tree), layout) in [&mut self.content, &mut self.resting, &mut self.action]
            .into_iter()
            .zip(&mut tree.children)
            .zip(layout.children())
        {
            element
                .as_widget_mut()
                .operate(tree, layout, renderer, operation);
        }
    }
    fn update(
        &mut self,
        tree: &mut Tree,
        event: &Event,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        renderer: &iced::Renderer,
        clipboard: &mut dyn Clipboard,
        shell: &mut Shell<'_, Message>,
        viewport: &Rectangle,
    ) {
        let hovered = cursor.is_over(layout.bounds()) && cursor.is_over(*viewport);
        let previous = tree.state.downcast_mut::<bool>();
        if *previous != hovered {
            *previous = hovered;
            shell.request_redraw();
        }
        self.action.as_widget_mut().update(
            &mut tree.children[2],
            event,
            layout.children().nth(2).expect("action"),
            if hovered {
                cursor
            } else {
                mouse::Cursor::Unavailable
            },
            renderer,
            clipboard,
            shell,
            viewport,
        );
        if !shell.is_event_captured() {
            self.content.as_widget_mut().update(
                &mut tree.children[0],
                event,
                layout.children().next().expect("content"),
                cursor,
                renderer,
                clipboard,
                shell,
                viewport,
            );
        }
    }
    fn mouse_interaction(
        &self,
        tree: &Tree,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
        renderer: &iced::Renderer,
    ) -> mouse::Interaction {
        let base = self.content.as_widget().mouse_interaction(
            &tree.children[0],
            layout.children().next().expect("content"),
            cursor,
            viewport,
            renderer,
        );
        if cursor.is_over(layout.bounds()) {
            base.max(self.action.as_widget().mouse_interaction(
                &tree.children[2],
                layout.children().nth(2).expect("action"),
                cursor,
                viewport,
                renderer,
            ))
        } else {
            base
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
        self.content.as_widget().draw(
            &tree.children[0],
            renderer,
            theme,
            style,
            layout.children().next().expect("content"),
            cursor,
            viewport,
        );
        let hovered = cursor.is_over(layout.bounds()) && cursor.is_over(*viewport);
        let (element, index) = if hovered {
            (&self.action, 2)
        } else {
            (&self.resting, 1)
        };
        element.as_widget().draw(
            &tree.children[index],
            renderer,
            theme,
            style,
            layout.children().nth(index).expect("trailing"),
            cursor,
            viewport,
        );
    }
    fn overlay<'a>(
        &'a mut self,
        tree: &'a mut Tree,
        layout: Layout<'a>,
        renderer: &iced::Renderer,
        viewport: &Rectangle,
        translation: Vector,
    ) -> Option<overlay::Element<'a, Message, iced::Theme, iced::Renderer>> {
        if *tree.state.downcast_ref::<bool>() {
            self.action.as_widget_mut().overlay(
                &mut tree.children[2],
                layout.children().nth(2).expect("action"),
                renderer,
                viewport,
                translation,
            )
        } else {
            None
        }
    }
}
