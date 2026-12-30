mod attention;
mod browser_panel;
mod chat_messages;
mod composer;
mod drafts;
mod filing;
mod footer;
mod fork_actions;
mod images;
mod long_reply;
mod notes;
mod panels_and_menus;
mod projects;
mod questionnaires;
mod session_lifecycle;
mod session_navigation;
mod settings_panel;
mod sidebar;
mod tool_activity;
mod transcript_layout;
mod worktree_handoff;

use super::*;
use iced::advanced::widget::Id;
use radar_core::store::Settings;

async fn settle_turns(h: &Harness) {
    let mut changes = h.subscribe();
    while h.all().iter().any(|c| c.is_turn_active()) {
        changes.changed().await.unwrap();
    }
}

fn snapshot(session: Session) -> ConversationSnapshot {
    ConversationSnapshot {
        session: Arc::new(session),
        revision: 0,
        activity: Activity::Idle,
        status: ConversationStatus::Ready,
        turn_usage: Default::default(),
    }
}

pub(super) fn app() -> App {
    App::new(crate::Launch::Smoke, Arc::new(AtomicBool::new(false))).0
}

fn sidebar_status(app: &App, id: &str) -> SessionStatus {
    app.sidebar_rows
        .iter()
        .find_map(|row| match row {
            SidebarRow::Session(i, status) if app.sessions[*i].id == id => Some(*status),
            _ => None,
        })
        .expect("visible sidebar session")
}

pub(super) async fn stored_session(app: &mut App, path: PathBuf) {
    let session = Session::new(path, &app.catalog.settings);
    let id = session.id.clone();
    let h = app.harness.as_ref().unwrap();
    h.store.save_session(&session).unwrap();
    h.insert(session);
    dispatch(app, Message::Select(id)).await;
}
pub(super) async fn dispatch(app: &mut App, message: Message) {
    let task = app.update(message);
    drain(app, task).await;
    settle_panel(app);
}

fn settle_panel(app: &mut App) {
    if let Some(motion) = &app.panel_motion {
        let _ = app.update(Message::AnimationFrame(
            motion.last + Duration::from_secs(2),
        ));
    }
}
pub(super) async fn drain(app: &mut App, task: Task<Message>) {
    use iced::futures::StreamExt;
    let mut image_renderer = None;
    let mut pending = std::collections::VecDeque::from([task]);
    while let Some(task) = pending.pop_front() {
        if let Some(mut stream) = iced_runtime::task::into_stream(task) {
            while let Some(action) = stream.next().await {
                match action {
                    iced_runtime::Action::Output(message) => pending.push_back(app.update(message)),
                    iced_runtime::Action::Image(iced_runtime::image::Action::Allocate(
                        handle,
                        sender,
                    )) => {
                        use iced::advanced::image::Renderer as _;
                        let renderer =
                            image_renderer.get_or_insert_with(|| crate::test_renderer::new(16.));
                        sender.send(renderer.load_image(&handle)).unwrap();
                    }
                    _ => {}
                }
            }
        }
    }
}
async fn drive_ui_messages(
    view: fn(&App) -> Element<'_, Message>,
    app: &mut App,
    renderer: &mut iced::Renderer,
    cache: &mut iced_runtime::user_interface::Cache,
    size: Size,
    messages: Vec<Message>,
) {
    use iced::futures::StreamExt;
    let mut pending: std::collections::VecDeque<_> = messages.into();
    while let Some(message) = pending.pop_front() {
        let task = app.update(message);
        if let Some(mut stream) = iced_runtime::task::into_stream(task) {
            while let Some(action) = stream.next().await {
                match action {
                    iced_runtime::Action::Widget(mut op) => {
                        let mut ui = iced_runtime::UserInterface::build(
                            view(app),
                            size,
                            std::mem::take(cache),
                            renderer,
                        );
                        ui.operate(renderer, op.as_mut());
                        let _ = op.finish();
                        *cache = ui.into_cache();
                    }
                    iced_runtime::Action::Output(msg) => pending.push_back(msg),
                    _ => (),
                }
            }
        }
    }
}

async fn menu_paste(app: &mut App, value: &str) -> Message {
    use iced::futures::StreamExt;
    let paste = app.update(Message::TextAction(text_menu::Action::Paste));
    let mut actions = iced_runtime::task::into_stream(paste).unwrap();
    let Some(iced_runtime::Action::Clipboard(iced_runtime::clipboard::Action::Read {
        channel,
        ..
    })) = actions.next().await
    else {
        panic!("missing clipboard read")
    };
    channel.send(Some(value.into())).unwrap();
    let Some(iced_runtime::Action::Output(pasted)) = actions.next().await else {
        panic!("missing paste")
    };
    pasted
}

pub(super) async fn copied_text(task: Task<Message>) -> String {
    use iced::futures::StreamExt;
    let mut stream = iced_runtime::task::into_stream(task).expect("copy action");
    let mut copied = None;
    while let Some(action) = stream.next().await {
        if let iced_runtime::Action::Clipboard(iced_runtime::clipboard::Action::Write {
            target,
            contents,
        }) = action
        {
            assert_eq!(target, iced::advanced::clipboard::Kind::Standard);
            assert!(
                copied.replace(contents).is_none(),
                "one clipboard write per copy"
            );
        }
    }
    copied.expect("clipboard write")
}

async fn send_current(app: &mut App) {
    dispatch(app, Message::Send(app.current().unwrap().id.clone())).await;
}

fn composer_enter(app: &App) -> Message {
    let mut renderer = header_renderer();
    let mut ui = iced_runtime::UserInterface::build(
        app.composer_editor(&app.current().unwrap().id, false),
        Size::new(600., 200.),
        Default::default(),
        &mut renderer,
    );
    ui.operate(
        &renderer,
        &mut iced::advanced::widget::operation::focusable::focus("composer".into()),
    );
    let Message::Event(enter) = footer_key(keyboard::key::Named::Enter) else {
        unreachable!()
    };
    let mut messages = vec![];
    ui.update(
        &[enter],
        mouse::Cursor::Unavailable,
        &mut renderer,
        &mut iced::advanced::clipboard::Null,
        &mut messages,
    );
    let [message] = messages.try_into().expect("one focused Enter action");
    message
}

async fn press_composer_enter(app: &mut App) {
    dispatch(app, composer_enter(app)).await;
}

async fn type_message(app: &mut App, message: &str) {
    dispatch(
        app,
        Message::Editor(text_editor::Action::Edit(text_editor::Edit::Paste(
            Arc::new(message.to_owned()),
        ))),
    )
    .await;
}

pub(super) async fn redraw_editors(app: &mut App, focus: Option<spellcheck::Field>) {
    use iced::futures::StreamExt;
    let mut messages = vec![];
    {
        let mut renderer = header_renderer();
        let size = Size::new(app.window_width, app.window_height);
        let mut ui =
            iced_runtime::UserInterface::build(app.view(), size, Default::default(), &mut renderer);
        let focus: Task<Message> = match focus {
            Some(spellcheck::Field::Draft) => match &app.active_questionnaire {
                Some(id) => app.questionnaires[id].focus().map(|_| unreachable!()),
                None => widget::operation::focus("composer"),
            },
            Some(spellcheck::Field::Notes) => widget::operation::focus("project-note"),
            None => Task::none(),
        };
        if let Some(mut actions) = iced_runtime::task::into_stream(focus) {
            while let Some(iced_runtime::Action::Widget(mut op)) = actions.next().await {
                ui.operate(&renderer, op.as_mut());
            }
        }
        let now = std::time::Instant::now() + Duration::from_secs(60);
        ui.update(
            &[iced::Event::Window(window::Event::RedrawRequested(now))],
            mouse::Cursor::Unavailable,
            &mut renderer,
            &mut iced::advanced::clipboard::Null,
            &mut messages,
        );
    }
    for message in messages {
        dispatch(app, message).await;
    }
}

fn header_renderer() -> iced::Renderer {
    crate::test_renderer::new(16.)
}

fn ui_bounds(view: Element<'_, Message>, size: iced::Size) -> UiBounds {
    let mut renderer = header_renderer();
    let mut ui = iced_runtime::UserInterface::build(
        view,
        size,
        iced_runtime::user_interface::Cache::new(),
        &mut renderer,
    );
    let mut bounds = UiBounds::default();
    ui.operate(&renderer, &mut bounds);
    bounds
}

pub(super) fn displayed_text(view: Element<'_, Message>, size: iced::Size) -> String {
    ui_bounds(view, size).text_content()
}
fn entry_text(app: &App, index: usize) -> String {
    displayed_text(
        app.entry_view(&app.current().unwrap().entries[index], index),
        iced::Size::new(900., 1350.),
    )
}

fn chat_text(app: &App) -> String {
    displayed_text(app.center(), iced::Size::new(930., 1350.))
}

fn right_click(
    ui: &mut iced_runtime::UserInterface<'_, Message, Theme, iced::Renderer>,
    renderer: &mut iced::Renderer,
    point: iced::Point,
) -> Message {
    let mut messages = vec![];
    ui.update(
        &[iced::Event::Mouse(mouse::Event::ButtonPressed(
            mouse::Button::Right,
        ))],
        mouse::Cursor::Available(point),
        renderer,
        &mut iced::advanced::clipboard::Null,
        &mut messages,
    );
    let [open] = messages.try_into().expect("context press on selected text");
    open
}

fn click_at(
    ui: &mut iced_runtime::UserInterface<'_, Message, Theme, iced::Renderer>,
    renderer: &mut iced::Renderer,
    point: iced::Point,
) -> Vec<Message> {
    let mut messages = Vec::new();
    ui.update(
        &[
            iced::Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)),
            iced::Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)),
        ],
        mouse::Cursor::Available(point),
        renderer,
        &mut iced::advanced::clipboard::Null,
        &mut messages,
    );
    messages
}

#[derive(Default)]
struct UiBounds {
    browser_page: Option<iced::Rectangle>,
    browser_field: Option<iced::Rectangle>,
    composer: Option<iced::Rectangle>,
    focused: Option<iced::advanced::widget::Id>,
    labels: Vec<(String, iced::Rectangle)>,
    containers: Vec<iced::Rectangle>,
    scrolls: HashMap<Id, (iced::Rectangle, f32)>,
}
impl iced::advanced::widget::Operation for UiBounds {
    fn traverse(&mut self, operate: &mut dyn FnMut(&mut dyn iced::advanced::widget::Operation)) {
        operate(self);
    }
    fn container(&mut self, _: Option<&iced::advanced::widget::Id>, bounds: iced::Rectangle) {
        self.containers.push(bounds);
    }
    fn focusable(
        &mut self,
        id: Option<&iced::advanced::widget::Id>,
        bounds: iced::Rectangle,
        state: &mut dyn iced::advanced::widget::operation::Focusable,
    ) {
        if ["browser-location", "browser-find"]
            .into_iter()
            .any(|name| id == Some(&iced::advanced::widget::Id::new(name)))
        {
            self.browser_field = Some(bounds);
        }
        if id == Some(&iced::advanced::widget::Id::new("browser-page")) {
            self.browser_page = Some(bounds);
        }
        if id == Some(&iced::advanced::widget::Id::new("composer")) {
            self.composer = Some(bounds);
        }
        if state.is_focused() {
            self.focused = id.cloned();
        }
    }
    fn scrollable(
        &mut self,
        id: Option<&iced::advanced::widget::Id>,
        bounds: iced::Rectangle,
        _: iced::Rectangle,
        translation: iced::Vector,
        _: &mut dyn iced::advanced::widget::operation::Scrollable,
    ) {
        if let Some(id) = id {
            self.scrolls.insert(id.clone(), (bounds, translation.y));
        }
    }
    fn text(
        &mut self,
        _: Option<&iced::advanced::widget::Id>,
        bounds: iced::Rectangle,
        value: &str,
    ) {
        self.labels.push((value.into(), bounds));
    }
}
impl UiBounds {
    fn text_content(&self) -> String {
        self.labels.iter().map(|(text, _)| text.as_str()).collect()
    }

    fn leftmost_control(&self) -> iced::Point {
        self.containers
            .iter()
            .min_by(|a, b| a.x.total_cmp(&b.x).then(a.width.total_cmp(&b.width)))
            .unwrap()
            .center()
    }
    fn top_rail_control(&self, width: f32) -> iced::Rectangle {
        *self
            .containers
            .iter()
            .filter(|r| r.x >= width - RAIL_WIDTH && r.width > 0.)
            .min_by(|a, b| a.center_y().total_cmp(&b.center_y()))
            .expect("control in right rail")
    }

    fn rightmost_control_at(&self, y: f32) -> iced::Rectangle {
        *self
            .containers
            .iter()
            .filter(|bounds| (bounds.center_y() - y).abs() < 0.5)
            .max_by(|a, b| {
                a.x.total_cmp(&b.x)
                    .then_with(|| b.width.total_cmp(&a.width))
            })
            .expect("control at row center")
    }
    fn scroll(&self, name: &'static str) -> iced::Rectangle {
        self.scrolls[&Id::new(name)].0
    }
    fn scroll_y(&self, name: &'static str) -> f32 {
        self.scrolls[&Id::new(name)].1
    }
    fn label(&self, value: &str) -> iced::Rectangle {
        self.labels
            .iter()
            .find(|(text, _)| text == value)
            .unwrap_or_else(|| panic!("missing label {value}"))
            .1
    }
}

fn word_delete_events(ctrl_w: bool) -> [iced::Event; 2] {
    let (key, code) = if ctrl_w {
        (
            keyboard::Key::Character("w".into()),
            keyboard::key::Code::KeyW,
        )
    } else {
        (
            keyboard::Key::Named(keyboard::key::Named::Backspace),
            keyboard::key::Code::Backspace,
        )
    };
    [
        iced::Event::Keyboard(keyboard::Event::ModifiersChanged(keyboard::Modifiers::CTRL)),
        iced::Event::Keyboard(keyboard::Event::KeyPressed {
            key: key.clone(),
            modified_key: key,
            physical_key: keyboard::key::Physical::Code(code),
            location: keyboard::Location::Standard,
            modifiers: keyboard::Modifiers::CTRL,
            text: None,
            repeat: false,
        }),
    ]
}

fn escape(repeat: bool) -> Message {
    let key = keyboard::Key::Named(keyboard::key::Named::Escape);
    Message::Event(iced::Event::Keyboard(keyboard::Event::KeyPressed {
        key: key.clone(),
        modified_key: key,
        physical_key: keyboard::key::Physical::Code(keyboard::key::Code::Escape),
        location: keyboard::Location::Standard,
        modifiers: keyboard::Modifiers::empty(),
        text: None,
        repeat,
    }))
}

fn user_entry(text: &str) -> Entry {
    Entry::new(
        EntryKind::User {
            questionnaire: None,
            skill_links: vec![],
            skills: vec![],
            tagged_files: vec![],
            attachments: vec![],
            sent_at: 1_750_000_123,
            steering: false,
        },
        text,
    )
}

fn word_delete_messages(
    ui: &mut iced_runtime::UserInterface<'_, Message, Theme, iced::Renderer>,
    renderer: &mut iced::Renderer,
    ctrl_w: bool,
) -> Vec<Message> {
    let mut messages = Vec::new();
    ui.update(
        &word_delete_events(ctrl_w),
        mouse::Cursor::Unavailable,
        renderer,
        &mut iced::advanced::clipboard::Null,
        &mut messages,
    );
    messages
}

async fn paste_image(app: &mut App, image: &radar_core::media::Media) {
    let _ = app.update(Message::Paste);
    dispatch(
        app,
        Message::AttachmentLoaded(Ok(crate::attachments::Input::Attachment(
            radar_core::chat_attachment::ChatAttachment::Image(image.clone()),
        ))),
    )
    .await;
}

fn select_chat_range(app: &App, start: usize, (entry, block, byte): (usize, usize, usize)) {
    let mut selection = app.chat_selection.borrow_mut();
    selection.anchor = Some(Position {
        entry: start,
        block: 0,
        byte: 0,
    });
    selection.focus = Some(Position { entry, block, byte });
}

pub(super) fn footer_key(key: keyboard::key::Named) -> Message {
    Message::Event(iced::Event::Keyboard(keyboard::Event::KeyPressed {
        key: keyboard::Key::Named(key),
        modified_key: keyboard::Key::Named(key),
        physical_key: keyboard::key::Physical::Code(keyboard::key::Code::Enter),
        location: keyboard::Location::Standard,
        modifiers: keyboard::Modifiers::empty(),
        text: None,
        repeat: false,
    }))
}
