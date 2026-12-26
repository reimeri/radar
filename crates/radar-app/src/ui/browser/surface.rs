use super::{Action, Message, gpu::Pixels, text_menu::Action as Edit};
use iced::{
    Element, Event, Length, Point, Rectangle, Size,
    advanced::{
        Clipboard, InputMethod, Layout, Shell, Widget, input_method, layout, renderer,
        widget::{Id, Operation, Tree, operation::Focusable, tree},
    },
    keyboard, mouse,
};
use radar_core::browser::UserCommand as Cmd;
use radar_core::browser::{Frame, RIGHT_BUTTON};
use std::{cell::Cell, rc::Rc};
#[derive(Default, Clone)]
pub(super) struct Focus(pub Rc<Cell<bool>>);
impl Focusable for Focus {
    fn is_focused(&self) -> bool {
        self.0.get()
    }
    fn focus(&mut self) {
        self.0.set(true);
    }
    fn unfocus(&mut self) {
        self.0.set(false);
    }
}
pub(super) struct Surface<'a> {
    pub id: &'a str,
    pub service: &'a radar_core::browser::Browser,
    pub frame: Option<&'a Frame>,
    pub interactive: bool,
    pub focus: Focus,
    pub disabled: bool,
    pub finding: bool,
    pub dip: (u32, u32),
    pub fixed: Option<(u32, u32)>,
}
impl Surface<'_> {
    fn preview(&self, bounds: Rectangle) -> Rectangle {
        let Some((w, h)) = self.fixed else {
            return bounds;
        };
        let scale = (bounds.width / w as f32)
            .min(bounds.height / h as f32)
            .min(1.);
        let size = Size::new(w as f32 * scale, h as f32 * scale);
        Rectangle::new(
            Point::new(
                bounds.center_x() - size.width / 2.,
                bounds.center_y() - size.height / 2.,
            ),
            size,
        )
    }
}
#[derive(Default)]
struct Input {
    buttons: i32,
    inside: bool,
    mods: keyboard::Modifiers,
    click: Option<iced::advanced::mouse::Click>,
    click_count: i32,
    point: Point,
    suppressed_keys: Vec<i32>,
}
fn native_keycode(physical: keyboard::key::Physical) -> i32 {
    use keyboard::key::{Code, Physical};
    let Physical::Code(code) = physical else {
        return 0;
    };
    let evdev = match code {
        Code::Escape => 1,
        Code::Digit1 => 2,
        Code::Digit2 => 3,
        Code::Digit3 => 4,
        Code::Digit4 => 5,
        Code::Digit5 => 6,
        Code::Digit6 => 7,
        Code::Digit7 => 8,
        Code::Digit8 => 9,
        Code::Digit9 => 10,
        Code::Digit0 => 11,
        Code::Minus => 12,
        Code::Equal => 13,
        Code::Backspace => 14,
        Code::Tab => 15,
        Code::KeyQ => 16,
        Code::KeyW => 17,
        Code::KeyE => 18,
        Code::KeyR => 19,
        Code::KeyT => 20,
        Code::KeyY => 21,
        Code::KeyU => 22,
        Code::KeyI => 23,
        Code::KeyO => 24,
        Code::KeyP => 25,
        Code::BracketLeft => 26,
        Code::BracketRight => 27,
        Code::Enter => 28,
        Code::ControlLeft => 29,
        Code::KeyA => 30,
        Code::KeyS => 31,
        Code::KeyD => 32,
        Code::KeyF => 33,
        Code::KeyG => 34,
        Code::KeyH => 35,
        Code::KeyJ => 36,
        Code::KeyK => 37,
        Code::KeyL => 38,
        Code::Semicolon => 39,
        Code::Quote => 40,
        Code::Backquote => 41,
        Code::ShiftLeft => 42,
        Code::Backslash => 43,
        Code::KeyZ => 44,
        Code::KeyX => 45,
        Code::KeyC => 46,
        Code::KeyV => 47,
        Code::KeyB => 48,
        Code::KeyN => 49,
        Code::KeyM => 50,
        Code::Comma => 51,
        Code::Period => 52,
        Code::Slash => 53,
        Code::ShiftRight => 54,
        Code::NumpadMultiply => 55,
        Code::AltLeft => 56,
        Code::Space => 57,
        Code::CapsLock => 58,
        Code::F1 => 59,
        Code::F2 => 60,
        Code::F3 => 61,
        Code::F4 => 62,
        Code::F5 => 63,
        Code::F6 => 64,
        Code::F7 => 65,
        Code::F8 => 66,
        Code::F9 => 67,
        Code::F10 => 68,
        Code::Numpad7 => 71,
        Code::Numpad8 => 72,
        Code::Numpad9 => 73,
        Code::NumpadSubtract => 74,
        Code::Numpad4 => 75,
        Code::Numpad5 => 76,
        Code::Numpad6 => 77,
        Code::NumpadAdd => 78,
        Code::Numpad1 => 79,
        Code::Numpad2 => 80,
        Code::Numpad3 => 81,
        Code::Numpad0 => 82,
        Code::NumpadDecimal => 83,
        Code::F11 => 87,
        Code::F12 => 88,
        Code::NumpadEnter => 96,
        Code::ControlRight => 97,
        Code::NumpadDivide => 98,
        Code::AltRight => 100,
        Code::Home => 102,
        Code::ArrowUp => 103,
        Code::PageUp => 104,
        Code::ArrowLeft => 105,
        Code::ArrowRight => 106,
        Code::End => 107,
        Code::ArrowDown => 108,
        Code::PageDown => 109,
        Code::Insert => 110,
        Code::Delete => 111,
        Code::SuperLeft => 125,
        Code::SuperRight => 126,
        _ => return 0,
    };
    evdev + 8
}
fn char_text(m: keyboard::Modifiers, text: Option<&str>) -> String {
    if m.command() || m.alt() {
        return String::new();
    }
    text.unwrap_or("")
        .chars()
        .filter_map(|c| match c {
            '\n' => Some('\r'),
            '\r' | '\t' => Some(c),
            c if c.is_control() => None,
            c => Some(c),
        })
        .collect()
}
fn keycode(k: &keyboard::Key, physical: keyboard::key::Physical) -> i32 {
    use keyboard::key::{Code, Physical};
    if let Physical::Code(c) = physical {
        let vk = match c {
            Code::Digit0 => 48,
            Code::Digit1 => 49,
            Code::Digit2 => 50,
            Code::Digit3 => 51,
            Code::Digit4 => 52,
            Code::Digit5 => 53,
            Code::Digit6 => 54,
            Code::Digit7 => 55,
            Code::Digit8 => 56,
            Code::Digit9 => 57,
            Code::F1 => 112,
            Code::F2 => 113,
            Code::F3 => 114,
            Code::F4 => 115,
            Code::F5 => 116,
            Code::F6 => 117,
            Code::F7 => 118,
            Code::F8 => 119,
            Code::F9 => 120,
            Code::F10 => 121,
            Code::F11 => 122,
            Code::F12 => 123,
            Code::Numpad0 => 96,
            Code::Numpad1 => 97,
            Code::Numpad2 => 98,
            Code::Numpad3 => 99,
            Code::Numpad4 => 100,
            Code::Numpad5 => 101,
            Code::Numpad6 => 102,
            Code::Numpad7 => 103,
            Code::Numpad8 => 104,
            Code::Numpad9 => 105,
            Code::NumpadEnter => 13,
            Code::NumpadAdd => 107,
            Code::NumpadSubtract => 109,
            Code::NumpadMultiply => 106,
            Code::NumpadDivide => 111,
            Code::NumpadDecimal => 110,
            Code::SuperLeft => 91,
            Code::SuperRight => 92,
            Code::Backquote => 0xc0,
            Code::Minus => 0xbd,
            Code::Equal => 0xbb,
            Code::BracketLeft => 0xdb,
            Code::BracketRight => 0xdd,
            Code::Backslash => 0xdc,
            Code::Semicolon => 0xba,
            Code::Quote => 0xde,
            Code::Comma => 0xbc,
            Code::Period => 0xbe,
            Code::Slash => 0xbf,
            _ => 0,
        };
        if vk != 0 {
            return vk;
        }
    }
    use keyboard::key::Named::*;
    match k {
        keyboard::Key::Character(_) => k
            .to_latin(physical)
            .filter(char::is_ascii_alphanumeric)
            .map_or(0, |c| c.to_ascii_uppercase() as i32),
        keyboard::Key::Named(n) => match n {
            Enter => 13,
            Tab => 9,
            Escape => 27,
            Space => 32,
            Backspace => 8,
            Delete => 46,
            Insert => 45,
            ArrowLeft => 37,
            ArrowUp => 38,
            ArrowRight => 39,
            ArrowDown => 40,
            Home => 36,
            End => 35,
            PageUp => 33,
            PageDown => 34,
            Shift => 16,
            Control => 17,
            Alt => 18,
            _ => 0,
        },
        _ => 0,
    }
}
fn modifiers(m: keyboard::Modifiers) -> i32 {
    2 * i32::from(m.shift())
        + 4 * i32::from(m.control())
        + 8 * i32::from(m.alt())
        + 128 * i32::from(m.logo())
}
fn button_flag(button: mouse::Button) -> Option<i32> {
    match button {
        mouse::Button::Left => Some(16),
        mouse::Button::Middle => Some(32),
        mouse::Button::Right => Some(RIGHT_BUTTON),
        _ => None,
    }
}
impl Focusable for Surface<'_> {
    fn is_focused(&self) -> bool {
        self.focus.is_focused()
    }
    fn focus(&mut self) {
        if !self.focus.0.replace(true) {
            let _ = self.service.user(self.id, Cmd::Focus { focus: true });
        }
    }
    fn unfocus(&mut self) {
        if self.focus.0.replace(false) {
            let _ = self.service.user(self.id, Cmd::Focus { focus: false });
        }
    }
}
impl Widget<Message, iced::Theme, iced::Renderer> for Surface<'_> {
    fn tag(&self) -> tree::Tag {
        tree::Tag::of::<Input>()
    }
    fn state(&self) -> tree::State {
        tree::State::new(Input::default())
    }
    fn size(&self) -> Size<Length> {
        Size::new(Length::Fill, Length::Fill)
    }
    fn layout(
        &mut self,
        _: &mut Tree,
        _: &iced::Renderer,
        limits: &layout::Limits,
    ) -> layout::Node {
        layout::atomic(limits, Length::Fill, Length::Fill)
    }
    fn operate(
        &mut self,
        _: &mut Tree,
        layout: Layout<'_>,
        _: &iced::Renderer,
        op: &mut dyn Operation,
    ) {
        op.focusable(
            Some(&Id::new("browser-page")),
            self.preview(layout.bounds()),
            self,
        );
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
        let state = tree.state.downcast_mut::<Input>();
        if let Event::Keyboard(keyboard::Event::ModifiersChanged(m)) = event {
            state.mods = *m;
            return;
        }
        let bounds = self.preview(layout.bounds());
        let pos = cursor.position_in(bounds);
        let tracking = if state.buttons != 0 {
            cursor.land()
        } else {
            cursor
        };
        if let Some(p) = tracking.position() {
            state.point = Point::new(p.x - bounds.x, p.y - bounds.y);
        }
        let left = state.inside && pos.is_none();
        if matches!(event, Event::Mouse(_)) {
            state.inside = pos.is_some();
        }
        let (x, y) = if bounds.width > 0. && bounds.height > 0. {
            (
                (state.point.x * self.dip.0 as f32 / bounds.width).floor() as i32,
                (state.point.y * self.dip.1 as f32 / bounds.height).floor() as i32,
            )
        } else {
            (0, 0)
        };
        if matches!(event, Event::Window(iced::window::Event::Unfocused)) {
            if state.buttons != 0 {
                let _ = self.service.user(self.id, Cmd::CaptureLost);
                state.buttons = 0;
            }
            state.suppressed_keys.clear();
            self.unfocus();
            return;
        }
        if self.disabled {
            if state.buttons != 0 {
                let _ = self.service.user(self.id, Cmd::CaptureLost);
                state.buttons = 0;
            }
            state.suppressed_keys.clear();
            return;
        }
        match event {
            Event::Mouse(mouse::Event::ButtonPressed(button)) => {
                let Some(flag) = button_flag(*button) else {
                    return;
                };
                if pos.is_none() {
                    state.suppressed_keys.clear();
                    self.unfocus();
                    return;
                }
                if !self.interactive {
                    return;
                }
                self.focus.focus();
                state.buttons |= flag;
                let click = iced::advanced::mouse::Click::new(state.point, *button, state.click);
                let count = match click.kind() {
                    iced::advanced::mouse::click::Kind::Single => 1,
                    iced::advanced::mouse::click::Kind::Double => 2,
                    iced::advanced::mouse::click::Kind::Triple => 3,
                };
                state.click = Some(click);
                state.click_count = count;
                let menu = (*button == mouse::Button::Right)
                    .then(|| cursor.position().expect("page press"));
                shell.publish(Message::Browser(Action::PageFocus(menu)));
                let _ = self.service.user(
                    self.id,
                    Cmd::Down {
                        button: flag,
                        x,
                        y,
                        count,
                        mods: modifiers(state.mods) | state.buttons,
                    },
                );
                shell.capture_event();
            }
            Event::Mouse(mouse::Event::ButtonReleased(button)) => {
                let Some(flag) = button_flag(*button) else {
                    return;
                };
                if state.buttons & flag == 0 {
                    return;
                }
                state.buttons &= !flag;
                let _ = self.service.user(
                    self.id,
                    Cmd::Up {
                        button: flag,
                        x,
                        y,
                        count: state.click_count.max(1),
                        mods: modifiers(state.mods) | state.buttons,
                    },
                );
                if state.buttons == 0 && pos.is_none() {
                    let _ = self.service.user(
                        self.id,
                        Cmd::Move {
                            leave: true,
                            x,
                            y,
                            mods: modifiers(state.mods),
                        },
                    );
                }
                shell.capture_event();
            }
            Event::Mouse(mouse::Event::CursorMoved { .. })
                if pos.is_some() || left || state.buttons != 0 =>
            {
                let _ = self.service.user(
                    self.id,
                    Cmd::Move {
                        leave: pos.is_none() && state.buttons == 0,
                        x,
                        y,
                        mods: modifiers(state.mods) | state.buttons,
                    },
                );
                if pos.is_some() || state.buttons != 0 {
                    shell.capture_event();
                }
            }
            Event::Mouse(mouse::Event::WheelScrolled { delta })
                if pos.is_some() && self.interactive =>
            {
                let (dx, dy) = match delta {
                    mouse::ScrollDelta::Lines { x, y } => (x * 40., y * 40.),
                    mouse::ScrollDelta::Pixels { x, y } => (*x, *y),
                };
                let _ = self.service.user(
                    self.id,
                    Cmd::Scroll {
                        mods: modifiers(state.mods) | state.buttons,
                        x,
                        y,
                        dx: dx.round() as i32,
                        dy: dy.round() as i32,
                    },
                );
                shell.capture_event();
            }
            Event::Keyboard(keyboard::Event::KeyPressed {
                key,
                modifiers: m,
                physical_key,
                location,
                text,
                ..
            }) if self.focus.is_focused() => {
                use keyboard::key::Named;
                let vk = keycode(key, *physical_key);
                let plain_cmd = m.command() && !m.shift() && !m.alt();
                let plain_alt = m.alt() && !m.command() && !m.shift();
                let latin = key.to_latin(*physical_key).map(|c| c.to_ascii_lowercase());
                let suppress = |state: &mut Input| {
                    if vk != 0 && !state.suppressed_keys.contains(&vk) {
                        state.suppressed_keys.push(vk);
                    }
                };
                if matches!(key.as_ref(), keyboard::Key::Named(Named::Escape)) && self.finding {
                    suppress(state);
                    shell.publish(Message::Browser(Action::EndFind));
                } else if plain_cmd && latin == Some('l') {
                    suppress(state);
                    shell.publish(Message::Browser(Action::AddressFocus));
                } else if plain_cmd && latin == Some('f') {
                    suppress(state);
                    shell.publish(Message::Browser(Action::FindFocus));
                } else if (plain_cmd && latin == Some('r'))
                    || matches!(key.as_ref(), keyboard::Key::Named(Named::F5))
                {
                    suppress(state);
                    let _ = self.service.user(self.id, Cmd::Reload);
                } else if let Some(action) = Edit::shortcut(key, *physical_key, *m)
                    && !matches!(action, Edit::History(_))
                {
                    suppress(state);
                    let command = match action {
                        Edit::Copy => Cmd::Copy,
                        Edit::Cut => Cmd::Cut,
                        Edit::SelectAll => Cmd::SelectAll,
                        Edit::Paste => {
                            if let Some(offer) = winit::platform::wayland::clipboard_offer() {
                                let _ = self.service.paste(self.id, move || offer.read_text());
                            }
                            shell.capture_event();
                            return;
                        }
                        _ => unreachable!("clipboard shortcut"),
                    };
                    if let Ok(Some(text)) = self.service.user_input(self.id, command, None) {
                        shell.publish(Message::Copy(text.to_string()));
                    }
                } else if plain_alt
                    && matches!(key.as_ref(), keyboard::Key::Named(Named::ArrowLeft))
                {
                    suppress(state);
                    let _ = self.service.user(self.id, Cmd::Back);
                } else if plain_alt
                    && matches!(key.as_ref(), keyboard::Key::Named(Named::ArrowRight))
                {
                    suppress(state);
                    let _ = self.service.user(self.id, Cmd::Forward);
                } else {
                    let _ = self.service.user(
                        self.id,
                        Cmd::Keydown {
                            code: vk,
                            native: native_keycode(*physical_key),
                            mods: modifiers(*m)
                                | (512 * i32::from(*location == keyboard::Location::Numpad)),
                            text: char_text(*m, text.as_deref()),
                        },
                    );
                }
                shell.capture_event();
            }
            Event::Keyboard(keyboard::Event::KeyReleased {
                key,
                physical_key,
                location,
                modifiers: m,
                ..
            }) => {
                let vk = keycode(key, *physical_key);
                if let Some(pos) = state.suppressed_keys.iter().position(|&k| k == vk) {
                    state.suppressed_keys.swap_remove(pos);
                    if self.focus.is_focused() {
                        shell.capture_event();
                    }
                } else if self.focus.is_focused() {
                    let _ = self.service.user(
                        self.id,
                        Cmd::Keyup {
                            code: vk,
                            native: native_keycode(*physical_key),
                            mods: modifiers(*m)
                                | (512 * i32::from(*location == keyboard::Location::Numpad)),
                        },
                    );
                    shell.capture_event();
                }
            }
            Event::InputMethod(input_method::Event::Commit(s)) if self.focus.is_focused() => {
                let _ = self.service.user(self.id, Cmd::Text { text: s.clone() });
                shell.capture_event();
            }
            Event::InputMethod(input_method::Event::Preedit(s, _)) if self.focus.is_focused() => {
                let _ = self.service.user(self.id, Cmd::Preedit { text: s.clone() });
                shell.capture_event();
            }
            Event::Window(iced::window::Event::RedrawRequested(_)) if self.focus.is_focused() => {
                shell.request_input_method(&InputMethod::<String>::Enabled {
                    cursor: Rectangle::new(
                        Point::new(bounds.x + state.point.x, bounds.y + state.point.y),
                        Size::new(2., 18.),
                    ),
                    purpose: input_method::Purpose::Normal,
                    preedit: None,
                });
            }
            _ => {}
        }
    }
    fn draw(
        &self,
        _: &Tree,
        renderer: &mut iced::Renderer,
        _: &iced::Theme,
        _: &renderer::Style,
        layout: Layout<'_>,
        _: mouse::Cursor,
        _: &Rectangle,
    ) {
        if let Some(frame) = self.frame {
            iced_wgpu::primitive::Renderer::draw_primitive(
                renderer,
                self.preview(layout.bounds()),
                Pixels(frame.clone()),
            );
        }
    }
}
impl<'a> From<Surface<'a>> for Element<'a, Message> {
    fn from(s: Surface<'a>) -> Self {
        Element::new(s)
    }
}
