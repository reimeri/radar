use crate::ui::Message;
use iced::{
    Element, Event, Length, Rectangle, Size, Vector,
    advanced::{
        Clipboard, Layout, Shell, Widget, layout, overlay, renderer,
        widget::{Id, Operation, Tree, operation::Scrollable, tree},
    },
    keyboard, mouse, touch,
};
use std::cell::Cell;

pub fn dismiss_layer(message: Message) -> Element<'static, Message> {
    Element::new(DismissLayer(message))
}

struct DismissLayer(Message);

impl Widget<Message, iced::Theme, iced::Renderer> for DismissLayer {
    fn size(&self) -> Size<Length> {
        Size::new(Length::Fill, Length::Fill)
    }

    fn layout(
        &mut self,
        _tree: &mut Tree,
        _renderer: &iced::Renderer,
        limits: &layout::Limits,
    ) -> layout::Node {
        layout::Node::new(limits.resolve(Length::Fill, Length::Fill, Size::ZERO))
    }

    fn update(
        &mut self,
        _tree: &mut Tree,
        event: &Event,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        _renderer: &iced::Renderer,
        _clipboard: &mut dyn Clipboard,
        shell: &mut Shell<'_, Message>,
        _viewport: &Rectangle,
    ) {
        if cursor.is_over(layout.bounds())
            && matches!(
                event,
                Event::Mouse(
                    mouse::Event::ButtonPressed(mouse::Button::Left | mouse::Button::Right)
                        | mouse::Event::WheelScrolled { .. }
                ) | Event::Touch(touch::Event::FingerPressed { .. })
            )
        {
            shell.publish(self.0.clone());
        }
    }

    fn draw(
        &self,
        _tree: &Tree,
        _renderer: &mut iced::Renderer,
        _theme: &iced::Theme,
        _style: &renderer::Style,
        _layout: Layout<'_>,
        _cursor: mouse::Cursor,
        _viewport: &Rectangle,
    ) {
    }
}

#[derive(Clone, Debug)]
pub enum Press {
    Resize(bool),
    SessionMenu(String),
    ProjectMenu(std::path::PathBuf),
    PickProject(std::path::PathBuf, Id, Option<Id>),
    SpellingMenu(crate::spellcheck::Target),
    TextMenu(crate::ui::text_menu::Target),
}

pub const PROJECT_PICKER: Id = Id::new("project-picker");
pub const FAVORITE_PROJECTS: Id = Id::new("favorite-projects");

#[derive(Debug, Clone, Copy)]
pub enum ProjectSource {
    Picker {
        badge: Option<Rectangle>,
        name: Option<Rectangle>,
    },
    Shortcut(Rectangle),
}

struct ProjectBounds {
    badge_id: Id,
    name_id: Option<Id>,
    scroll: Vector,
    viewport: Rectangle,
    badge: Option<Rectangle>,
    name: Option<Rectangle>,
}

impl Operation for ProjectBounds {
    fn traverse(&mut self, visit: &mut dyn FnMut(&mut dyn Operation)) {
        visit(self);
    }

    fn scrollable(
        &mut self,
        id: Option<&Id>,
        viewport: Rectangle,
        _: Rectangle,
        offset: Vector,
        _: &mut dyn Scrollable,
    ) {
        if id == Some(&PROJECT_PICKER) || id == Some(&FAVORITE_PROJECTS) {
            self.viewport = viewport;
            self.scroll = offset;
        }
    }

    fn container(&mut self, id: Option<&Id>, bounds: Rectangle) {
        let Some(id) = id else { return };
        let rect = bounds - self.scroll;
        if id == &self.badge_id {
            self.badge = (self.name_id.is_none() || rect.is_within(&self.viewport)).then_some(rect);
        } else if Some(id) == self.name_id.as_ref() {
            self.name = rect.is_within(&self.viewport).then_some(rect);
        }
    }
}

pub fn pointer_input(
    content: Element<'_, Message>,
    capture_keyboard: bool,
    selection: crate::chat_selection::Shared,
) -> Element<'_, Message> {
    Element::new(PointerInput {
        content,
        capture_keyboard,
        selection,
    })
}

struct PointerInput<'a> {
    content: Element<'a, Message>,
    capture_keyboard: bool,
    selection: crate::chat_selection::Shared,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Drag {
    Mouse,
    Touch(touch::Finger),
}

#[derive(Default)]
struct State {
    dragging: Cell<Option<Drag>>,
    menu_pointer_active: bool,
}

impl Widget<Message, iced::Theme, iced::Renderer> for PointerInput<'_> {
    fn tag(&self) -> tree::Tag {
        tree::Tag::of::<State>()
    }

    fn state(&self) -> tree::State {
        tree::State::new(State::default())
    }

    fn children(&self) -> Vec<Tree> {
        vec![Tree::new(&self.content)]
    }

    fn diff(&self, tree: &mut Tree) {
        tree.diff_children(std::slice::from_ref(&self.content));
    }

    fn size(&self) -> Size<Length> {
        self.content.as_widget().size()
    }

    fn size_hint(&self) -> Size<Length> {
        self.content.as_widget().size_hint()
    }

    fn layout(
        &mut self,
        tree: &mut Tree,
        renderer: &iced::Renderer,
        limits: &layout::Limits,
    ) -> layout::Node {
        self.content
            .as_widget_mut()
            .layout(&mut tree.children[0], renderer, limits)
    }

    fn operate(
        &mut self,
        tree: &mut Tree,
        layout: Layout<'_>,
        renderer: &iced::Renderer,
        operation: &mut dyn Operation,
    ) {
        self.content
            .as_widget_mut()
            .operate(&mut tree.children[0], layout, renderer, operation);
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
        let state = tree.state.downcast_mut::<State>();
        if !self.capture_keyboard
            || matches!(event, Event::Keyboard(keyboard::Event::KeyPressed { .. }))
        {
            state.menu_pointer_active = false;
        } else if matches!(
            event,
            Event::Mouse(
                mouse::Event::CursorMoved { .. }
                    | mouse::Event::CursorLeft
                    | mouse::Event::WheelScrolled { .. }
            )
        ) {
            state.menu_pointer_active = true;
        }
        if self.capture_keyboard
            && matches!(
                event,
                Event::Keyboard(
                    keyboard::Event::KeyPressed { .. } | keyboard::Event::KeyReleased { .. }
                ) | Event::InputMethod(_)
            )
        {
            shell.capture_event();
            return;
        }
        if let Event::Keyboard(keyboard::Event::KeyPressed {
            key,
            physical_key,
            modifiers,
            ..
        }) = event
        {
            if modifiers.command()
                && key.to_latin(*physical_key) == Some('c')
                && self.selection.borrow().range().is_some()
            {
                shell.publish(Message::CopySelection);
                shell.capture_event();
                return;
            }
            if (matches!(key, keyboard::Key::Character(_))
                && !modifiers.command()
                && !modifiers.alt()
                && !modifiers.logo())
                || matches!(
                    key,
                    keyboard::Key::Named(
                        keyboard::key::Named::Escape
                            | keyboard::key::Named::Tab
                            | keyboard::key::Named::Enter
                            | keyboard::key::Named::Backspace
                            | keyboard::key::Named::Delete
                            | keyboard::key::Named::ArrowLeft
                            | keyboard::key::Named::ArrowRight
                            | keyboard::key::Named::ArrowUp
                            | keyboard::key::Named::ArrowDown
                            | keyboard::key::Named::Home
                            | keyboard::key::Named::End
                            | keyboard::key::Named::PageUp
                            | keyboard::key::Named::PageDown
                    )
                )
            {
                self.selection.borrow_mut().clear();
                shell.request_redraw();
            }
        }
        if matches!(event, Event::Window(iced::window::Event::Unfocused)) {
            self.selection.borrow_mut().clear();
            shell.request_redraw();
        }
        if matches!(
            event,
            Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left))
        ) {
            self.selection.borrow_mut().begin_press();
            shell.request_redraw();
        }
        if crate::chat_selection::selection_motion(event) {
            self.selection.borrow_mut().begin_motion();
        }
        let mut messages = Vec::new();
        let mut child_shell = Shell::new(&mut messages);
        self.content.as_widget_mut().update(
            &mut tree.children[0],
            event,
            layout,
            cursor,
            renderer,
            clipboard,
            &mut child_shell,
            viewport,
        );
        let root = std::cell::RefCell::new((&mut self.content, &mut tree.children[0]));
        shell.merge(child_shell, |message| match message {
            Message::PreviewTheme(_) if !state.menu_pointer_active => Message::Ignore,
            Message::OpenImage(target, Some(mut source)) => {
                let position = cursor.position().expect("image activation has a cursor");
                source.translate(Vector::new(position.x, position.y));
                Message::OpenImage(target, Some(source))
            }
            Message::Questionnaire(id, mut message)
                if matches!(
                    event,
                    Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Right))
                ) =>
            {
                if let crate::questionnaire::Action::Editor(
                    iced::widget::text_editor::Action::Click(point),
                ) = message.action
                {
                    message.action = crate::questionnaire::Action::ContextClick(point);
                }
                Message::Questionnaire(id, message)
            }
            Message::Press(press) => {
                let position = match event {
                    Event::Touch(touch::Event::FingerPressed { position, .. }) => *position,
                    _ => cursor.position().expect("press has a cursor position"),
                };
                match press {
                    Press::PickProject(path, badge_id, name_id) => {
                        let mut bounds = ProjectBounds {
                            badge_id,
                            name_id,
                            scroll: Vector::ZERO,
                            viewport: Rectangle::default(),
                            badge: None,
                            name: None,
                        };
                        let (content, tree) = &mut *root.borrow_mut();
                        content
                            .as_widget_mut()
                            .operate(tree, layout, renderer, &mut bounds);
                        let source = if bounds.name_id.is_some() {
                            ProjectSource::Picker {
                                badge: bounds.badge,
                                name: bounds.name,
                            }
                        } else if let Some(badge) = bounds.badge {
                            ProjectSource::Shortcut(badge)
                        } else {
                            return Message::Create(path);
                        };
                        Message::PickedProject(path, source)
                    }
                    Press::Resize(right) => {
                        let drag = match event {
                            Event::Touch(touch::Event::FingerPressed { id, .. }) => {
                                Drag::Touch(*id)
                            }
                            _ => Drag::Mouse,
                        };
                        state.dragging.set(Some(drag));
                        Message::ResizeStart(right, position)
                    }
                    Press::SessionMenu(id) => Message::SessionMenu(id, position),
                    Press::ProjectMenu(path) => Message::ProjectMenu(path, position),
                    Press::TextMenu(target) => Message::TextMenu(target, position),
                    Press::SpellingMenu(target) => Message::SpellingMenu(target, position),
                }
            }
            message => message,
        });
        if matches!(
            event,
            Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left))
        ) {
            self.selection.borrow_mut().finish_press();
        }
        if crate::chat_selection::selection_motion(event)
            && self.selection.borrow_mut().finish_motion()
        {
            shell.request_redraw();
        }
        if matches!(
            event,
            Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left))
        ) {
            self.selection.borrow_mut().dragging = false;
        }
        if let Some(drag) = state.dragging.get() {
            match (drag, event) {
                (_, Event::Window(iced::window::Event::Unfocused)) => state.dragging.set(None),
                (Drag::Mouse, Event::Mouse(mouse::Event::CursorMoved { .. })) => {
                    shell.publish(Message::Event(event.clone()));
                }
                (Drag::Mouse, Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left))) => {
                    state.dragging.set(None);
                    shell.publish(Message::Event(event.clone()));
                }
                (Drag::Touch(active), Event::Touch(touch::Event::FingerMoved { id, .. }))
                    if *id == active =>
                {
                    shell.publish(Message::Event(event.clone()));
                }
                (
                    Drag::Touch(active),
                    Event::Touch(
                        touch::Event::FingerLifted { id, .. } | touch::Event::FingerLost { id, .. },
                    ),
                ) if *id == active => {
                    state.dragging.set(None);
                    shell.publish(Message::Event(event.clone()));
                }
                _ => {}
            }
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
        self.content.as_widget().mouse_interaction(
            &tree.children[0],
            layout,
            cursor,
            viewport,
            renderer,
        )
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
            layout,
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
        self.content.as_widget_mut().overlay(
            &mut tree.children[0],
            layout,
            renderer,
            viewport,
            translation,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use iced::{
        Point,
        advanced::{clipboard, widget::operation},
        widget::{column, mouse_area, scrollable, space},
        window,
    };
    use iced_runtime::{UserInterface, user_interface};

    fn divider() -> Element<'static, Message> {
        pointer_input(
            mouse_area(space().width(5).height(200))
                .on_press(Message::Press(Press::Resize(false)))
                .into(),
            false,
            Default::default(),
        )
    }

    #[test]
    fn menu_capture_blocks_keyboard_and_ime_from_focused_input() {
        for capture in [false, true] {
            let mut renderer = crate::test_renderer::new(16.);
            let view = pointer_input(
                iced::widget::text_input("", "")
                    .id("composer")
                    .on_input(Message::Search)
                    .on_submit(Message::Send("session".into()))
                    .into(),
                capture,
                Default::default(),
            );
            let mut ui = UserInterface::build(
                view,
                Size::new(300., 40.),
                user_interface::Cache::new(),
                &mut renderer,
            );
            ui.operate(
                &renderer,
                &mut operation::focusable::focus("composer".into()),
            );
            let mut messages = Vec::new();
            ui.update(
                &[
                    Event::InputMethod(iced::advanced::input_method::Event::Commit("界".into())),
                    Event::Keyboard(iced::keyboard::Event::KeyPressed {
                        key: iced::keyboard::Key::Named(iced::keyboard::key::Named::Enter),
                        modified_key: iced::keyboard::Key::Named(iced::keyboard::key::Named::Enter),
                        physical_key: iced::keyboard::key::Physical::Code(
                            iced::keyboard::key::Code::Enter,
                        ),
                        location: iced::keyboard::Location::Standard,
                        modifiers: iced::keyboard::Modifiers::empty(),
                        text: None,
                        repeat: false,
                    }),
                ],
                mouse::Cursor::Unavailable,
                &mut renderer,
                &mut clipboard::Null,
                &mut messages,
            );
            if capture {
                assert!(messages.is_empty());
            } else {
                assert!(
                    messages
                        .iter()
                        .any(|m| matches!(m, Message::Search(value) if value == "界"))
                );
                assert!(messages.iter().any(|m| matches!(m, Message::Send(_))));
            }
        }
    }

    #[test]
    fn motion_only_publishes_during_drag_including_same_batch_and_rebuild() {
        let mut renderer = crate::test_renderer::new(16.);
        let bounds = Size::new(600., 400.);
        let mut ui = UserInterface::build(
            divider(),
            bounds,
            user_interface::Cache::new(),
            &mut renderer,
        );
        let mut messages = Vec::new();
        let start = Point::new(2., 53.);
        let moved = Point::new(147., 91.);
        let motion = Event::Mouse(mouse::Event::CursorMoved { position: moved });
        let (state, _) = ui.update(
            std::slice::from_ref(&motion),
            mouse::Cursor::Available(moved),
            &mut renderer,
            &mut clipboard::Null,
            &mut messages,
        );
        assert!(messages.is_empty(), "idle movement must not update the app");
        assert!(matches!(
            state,
            user_interface::State::Updated {
                redraw_request: window::RedrawRequest::Wait,
                ..
            }
        ));

        ui.update(
            &[
                Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)),
                motion.clone(),
            ],
            mouse::Cursor::Available(start),
            &mut renderer,
            &mut clipboard::Null,
            &mut messages,
        );
        assert!(
            matches!(messages.as_slice(), [Message::ResizeStart(false, point),
            Message::Event(Event::Mouse(mouse::Event::CursorMoved { position }))]
            if *point == start && *position == moved)
        );
        messages.clear();

        let mut ui = UserInterface::build(divider(), bounds, ui.into_cache(), &mut renderer);
        ui.update(
            &[
                motion.clone(),
                Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)),
                motion,
            ],
            mouse::Cursor::Available(moved),
            &mut renderer,
            &mut clipboard::Null,
            &mut messages,
        );
        assert!(
            matches!(
                messages.as_slice(),
                [
                    Message::Event(Event::Mouse(mouse::Event::CursorMoved { .. })),
                    Message::Event(Event::Mouse(mouse::Event::ButtonReleased(
                        mouse::Button::Left
                    )))
                ]
            ),
            "release outside the divider must stop subsequent motion messages"
        );
        messages.clear();

        let finger = touch::Finger(1);
        let other = touch::Finger(2);
        ui.update(
            &[
                Event::Touch(touch::Event::FingerPressed {
                    id: finger,
                    position: start,
                }),
                Event::Touch(touch::Event::FingerMoved {
                    id: other,
                    position: Point::new(220., 60.),
                }),
                Event::Touch(touch::Event::FingerLifted {
                    id: other,
                    position: Point::new(220., 60.),
                }),
                Event::Touch(touch::Event::FingerMoved {
                    id: finger,
                    position: moved,
                }),
                Event::Touch(touch::Event::FingerLifted {
                    id: finger,
                    position: moved,
                }),
                Event::Touch(touch::Event::FingerMoved {
                    id: finger,
                    position: Point::new(150., 60.),
                }),
            ],
            mouse::Cursor::Available(Point::new(4., 80.)),
            &mut renderer,
            &mut clipboard::Null,
            &mut messages,
        );
        assert!(matches!(
            messages.as_slice(),
            [
                Message::ResizeStart(false, point),
                Message::Event(Event::Touch(touch::Event::FingerMoved { id, position })),
                Message::Event(Event::Touch(touch::Event::FingerLifted { id: lifted, .. })),
            ] if *point == start && *id == finger && *position == moved && *lifted == finger
        ));
    }

    #[test]
    fn scrolled_session_press_uses_window_coordinates_and_preserves_left_click() {
        let mut renderer = crate::test_renderer::new(16.);
        let row = mouse_area(
            iced::widget::button(space().width(180).height(70))
                .padding(0)
                .on_press(Message::Select("session".into())),
        )
        .on_right_press(Message::Press(Press::SessionMenu("session".into())));
        let view = pointer_input(
            scrollable(column![space().height(500), row])
                .id("sessions")
                .width(200)
                .height(100)
                .into(),
            false,
            Default::default(),
        );
        let mut ui = UserInterface::build(
            view,
            Size::new(600., 400.),
            user_interface::Cache::new(),
            &mut renderer,
        );
        ui.operate(
            &renderer,
            &mut operation::scrollable::scroll_to(
                "sessions".into(),
                operation::scrollable::AbsoluteOffset {
                    x: Some(0.),
                    y: Some(450.),
                },
            ),
        );
        let cursor = Point::new(37., 63.);
        let mut messages = Vec::new();
        ui.update(
            &[Event::Mouse(mouse::Event::ButtonPressed(
                mouse::Button::Right,
            ))],
            mouse::Cursor::Available(cursor),
            &mut renderer,
            &mut clipboard::Null,
            &mut messages,
        );
        assert!(
            matches!(messages.as_slice(), [Message::SessionMenu(id, position)]
            if id == "session" && *position == cursor)
        );
        messages.clear();
        ui.update(
            &[
                Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)),
                Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)),
            ],
            mouse::Cursor::Available(cursor),
            &mut renderer,
            &mut clipboard::Null,
            &mut messages,
        );
        assert!(matches!(messages.as_slice(), [Message::Select(id)] if id == "session"));
    }
}
