use crate::{
    ellipsized_text::{ellipsized_text, shrinking_ellipsized_text},
    icons::{self, Icon},
    theme,
};
use iced::futures::SinkExt;
use iced::{
    Element, Fill, Subscription,
    advanced::graphics::text::cosmic_text::LineIter,
    keyboard,
    widget::{column, container, row, text, text_editor},
};
use radar_core::{
    file_index::{Response, SearchPhase, Service},
    file_tags::{self, Token},
    skills::{self, Catalog},
};
use std::{
    collections::HashMap,
    hash::{Hash, Hasher},
    ops::Range,
    path::PathBuf,
    sync::Arc,
};

#[derive(Clone, Debug)]
pub enum Message {
    Results(Response),
    Skills(u64, Result<Catalog, String>),
    Move(bool),
    PendingEnter,
    Dismiss,
    Accept {
        request: u64,
        generation: u64,
        path: Option<String>,
    },
    Refresh,
}
#[derive(Default)]
pub struct Completion {
    service: Option<Arc<Service>>,
    session: Option<String>,
    token: Option<(usize, Trigger, Token)>,
    dismissed: Option<(usize, Trigger, Token)>,
    awaiting_path_check: bool,
    skill_epoch: u64,
    catalog: Catalog,
    loading_skills: bool,
    skill_rows: Vec<usize>,
    pub skill_spans: Arc<SkillSpans>,
    request: u64,
    response: Response,
    selected: usize,
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum Trigger {
    File,
    Skill,
    Command,
}

pub const COMPACT: &str = "/compact";

impl Completion {
    pub fn workspace(
        &mut self,
        session: Option<(String, PathBuf)>,
        cache: PathBuf,
    ) -> Result<(), radar_core::Error> {
        let (id, root) = session.unzip();
        let same_root = self.service.as_ref().map(|s| &s.root) == root.as_ref();
        if self.session == id && same_root {
            return Ok(());
        }
        self.session = id;
        self.token = None;
        self.dismissed = None;
        self.response = Response::default();
        self.request += 1;
        if let Some(service) = &self.service {
            service.cancel_query();
        }
        if !same_root {
            self.skill_epoch += 1;
            self.catalog = Catalog::default();
            self.loading_skills = root.is_some();
            self.service = None;
            if let Some(root) = root {
                self.service = Some(Service::open(root, cache)?);
            }
        }
        Ok(())
    }
    pub fn scan_skills(&mut self, editor: &text_editor::Content) {
        let text = editor.text();
        let mut spans = SkillSpans::new();
        if text.contains('$') {
            let mut tokens = self.catalog.tokens(&text).peekable();
            for (index, (bytes, _)) in LineIter::new(&text).enumerate() {
                while let Some((range, skill)) =
                    tokens.next_if(|(range, _)| range.start < bytes.end)
                {
                    spans.entry(index).or_default().push((
                        range.start - bytes.start..range.end - bytes.start,
                        skill.is_some(),
                    ));
                }
                if tokens.peek().is_none() {
                    break;
                }
            }
        }
        self.skill_spans = Arc::new(spans);
    }
    pub fn edited(&mut self, editor: &text_editor::Content) {
        self.scan_skills(editor);
        self.cursor_moved(editor);
    }
    pub fn cursor_moved(&mut self, editor: &text_editor::Content) {
        let cursor = editor.cursor();
        let next = if cursor.selection.is_none() {
            editor.line(cursor.position.line).and_then(|line| {
                let text = line.text.as_ref();
                if text.starts_with('/')
                    && text != COMPACT
                    && COMPACT.starts_with(text)
                    && cursor.position.column == text.len()
                    && editor.line_count() == 1
                {
                    return Some((
                        0,
                        Trigger::Command,
                        Token {
                            range: 0..text.len(),
                            full_path: None,
                            query: Vec::new(),
                        },
                    ));
                }
                self.service.as_ref()?;
                let mut token = file_tags::active(text, cursor.position.column)?;
                if let Some(offset) = text[token.range.clone()].find(crate::pastes::MARKER) {
                    let end = token.range.start + offset;
                    token = file_tags::active(&text[..end], cursor.position.column)?;
                }
                let kind = if text.as_bytes()[token.range.start] == b'$' {
                    if !self
                        .skill_spans
                        .get(&cursor.position.line)?
                        .iter()
                        .any(|(r, _)| r == &token.range)
                    {
                        return None;
                    }
                    Trigger::Skill
                } else {
                    Trigger::File
                };
                Some((cursor.position.line, kind, token))
            })
        } else {
            None
        };
        if self.token == next {
            return;
        }
        let was_open = self.is_open();
        if self.dismissed != next {
            self.dismissed = None;
        }
        let same_token = self.token.as_ref().zip(next.as_ref()).is_some_and(
            |((line, kind, old), (new_line, new_kind, new))| {
                kind == new_kind && line == new_line && old.range.start == new.range.start
            },
        );
        self.awaiting_path_check = next
            .as_ref()
            .is_some_and(|(_, kind, token)| *kind == Trigger::File && token.full_path.is_some())
            && !(same_token && was_open);
        if !same_token {
            if matches!(next, Some((_, Trigger::Skill, _))) {
                self.skill_epoch += 1;
                self.loading_skills = true;
            }
            self.skill_rows.clear();
            self.response = Response::default();
            self.selected = 0;
        }
        self.token = next;
        if self.active_query() {
            self.query();
        } else if let Some(service) = &self.service {
            service.cancel_query();
            self.request += 1;
        }
    }
    fn picking_command(&self) -> bool {
        matches!(self.token, Some((_, Trigger::Command, _)))
    }
    fn picking_skill(&self) -> bool {
        matches!(self.token, Some((_, Trigger::Skill, _)))
    }
    fn query(&mut self) {
        if self.picking_command() {
            self.request += 1;
            self.response = Response {
                request: self.request,
                phase: SearchPhase::Complete,
                paths: vec![COMPACT.to_owned()],
                ..Default::default()
            };
            return;
        }
        if let (Some(service), Some((_, kind, token))) = (&self.service, &self.token) {
            self.request += 1;
            self.response.phase = SearchPhase::Pending;
            if *kind == Trigger::Skill {
                self.response = Response {
                    request: self.request,
                    phase: SearchPhase::Pending,
                    ..Default::default()
                };
                if !self.loading_skills {
                    let catalog = &self.catalog;
                    self.response.phase = SearchPhase::Complete;
                    let query = String::from_utf8_lossy(&token.query);
                    if token
                        .full_path
                        .as_deref()
                        .and_then(|id| std::str::from_utf8(id).ok())
                        .is_some_and(|id| catalog.resolve(id).is_some())
                    {
                        self.dismissed = self.token.clone();
                        return;
                    }
                    self.skill_rows = catalog
                        .skills
                        .iter()
                        .enumerate()
                        .filter(|(_, skill)| skill.matches(&query))
                        .map(|(i, _)| i)
                        .collect();
                    self.response.paths = self
                        .skill_rows
                        .iter()
                        .map(|&i| catalog.suggestion(&catalog.skills[i]))
                        .collect();
                    self.response.status = catalog.warnings.join("\n");
                }
                self.selected = 0;
            } else {
                service.query(self.request, token.query.clone(), token.full_path.clone());
            }
        }
    }
    fn active_query(&self) -> bool {
        self.token.is_some() && self.token != self.dismissed
    }
    pub fn is_open(&self) -> bool {
        self.active_query()
            && !self.awaiting_path_check
            && !(self.picking_skill() && self.loading_skills)
    }
    pub fn dismiss(&mut self) {
        self.dismissed = self.token.clone();
        if let Some(service) = &self.service {
            service.cancel_query();
        }
        self.request += 1;
    }
    pub fn update(&mut self, message: Message, editor: &mut text_editor::Content) -> bool {
        match message {
            Message::Dismiss => self.dismiss(),
            Message::Skills(epoch, result) => {
                if epoch != self.skill_epoch {
                    return false;
                }
                self.loading_skills = false;
                self.catalog = result.unwrap_or_else(|error| {
                    let mut catalog = Catalog::default();
                    catalog.warnings.push(error);
                    catalog
                });
                self.scan_skills(editor);
                if self.active_query() && self.picking_skill() {
                    self.query();
                }
            }
            Message::Results(response) => {
                if self.picking_command()
                    || self.picking_skill()
                    || response.request != self.request
                    || !self.active_query()
                {
                    return false;
                }
                if response.exact_path {
                    self.dismiss();
                    return false;
                }
                if response.phase == SearchPhase::Pending {
                    self.response.phase = SearchPhase::Pending;
                    self.response.status = response.status;
                    return false;
                }
                self.selected = self
                    .response
                    .paths
                    .get(self.selected)
                    .filter(|_| self.response.request == response.request)
                    .and_then(|path| response.paths.iter().position(|p| p == path))
                    .unwrap_or(0);
                self.response = response;
                self.awaiting_path_check = false;
            }
            Message::Move(down) if self.is_open() && !self.response.paths.is_empty() => {
                let n = self.response.paths.len();
                self.selected = if down {
                    (self.selected + 1) % n
                } else {
                    (self.selected + n - 1) % n
                };
            }
            Message::Accept {
                request,
                generation,
                path,
            } if self.is_open() => {
                if self.response.phase == SearchPhase::Pending
                    || request != self.request
                    || generation != self.response.generation
                    || self.response.request != self.request
                {
                    return false;
                }
                if let Some(path) = path.filter(|path| self.response.paths.contains(path))
                    && let Some((line, _, token)) = &self.token
                {
                    let mut cursor = editor.cursor();
                    cursor.position.line = *line;
                    cursor.position.column = token.range.end;
                    let mut start = cursor.position;
                    start.column = token.range.start;
                    cursor.selection = Some(start);
                    editor.move_to(cursor);
                    editor.perform(text_editor::Action::Edit(text_editor::Edit::Paste(
                        Arc::new(path),
                    )));
                    self.edited(editor);
                    self.dismiss();
                    return true;
                }
            }
            Message::Refresh => {
                if self.picking_skill() {
                    self.skill_epoch += 1;
                    self.loading_skills = true;
                } else if let Some(service) = &self.service {
                    service.refresh();
                }
                self.query();
            }
            _ => {}
        }
        false
    }
    pub fn accept_selected(&self) -> Message {
        Message::Accept {
            request: self.request,
            generation: self.response.generation,
            path: self.response.paths.get(self.selected).cloned(),
        }
    }
    pub fn enter(&self) -> Option<Message> {
        if self.active_query()
            && matches!(self.token, Some((_, Trigger::File, _)))
            && self.response.phase == SearchPhase::Pending
        {
            return Some(Message::PendingEnter);
        }
        (self.is_open() && !self.picking_command() && !self.response.paths.is_empty())
            .then(|| self.accept_selected())
    }

    pub fn binding(&self, event: &text_editor::KeyPress) -> Option<Message> {
        if !matches!(event.status, text_editor::Status::Focused { .. })
            || event.modifiers.command()
            || event.modifiers.alt()
            || event.modifiers.shift()
        {
            return None;
        }
        if event.key == keyboard::Key::Named(keyboard::key::Named::Enter) {
            return self.enter();
        }
        if !self.is_open() {
            return None;
        }
        if self.picking_command() {
            return (event.key == keyboard::Key::Named(keyboard::key::Named::Tab))
                .then(|| self.accept_selected());
        }
        if self.picking_skill() && self.response.paths.is_empty() {
            return None;
        }
        match event.key {
            keyboard::Key::Named(keyboard::key::Named::ArrowDown) => Some(Message::Move(true)),
            keyboard::Key::Named(keyboard::key::Named::ArrowUp) => Some(Message::Move(false)),
            keyboard::Key::Named(keyboard::key::Named::Tab) => Some(self.accept_selected()),
            _ => None,
        }
    }
    pub fn subscription(&self) -> Subscription<Message> {
        self.service
            .as_ref()
            .map_or_else(Subscription::none, |service| {
                let files = Subscription::run_with(Events(service.clone()), events);
                if self.loading_skills {
                    Subscription::batch([
                        files,
                        Subscription::run_with(
                            SkillLoad {
                                epoch: self.skill_epoch,
                                root: service.root.clone(),
                            },
                            skill_events,
                        ),
                    ])
                } else {
                    files
                }
            })
    }
    pub fn view(&self, colors: &theme::Colors) -> Element<'_, Message> {
        const VISIBLE: usize = 8;
        const INSET: f32 = 6.;
        const ROW_PADDING: [f32; 2] = [3., crate::growing_editor::PADDING - INSET];
        const LABEL_SIZE: f32 = 12.;
        let mut rows = column![].width(Fill);
        let start = self
            .selected
            .saturating_sub(VISIBLE - 2)
            .min(self.response.paths.len().saturating_sub(VISIBLE));
        for (index, path) in self
            .response
            .paths
            .iter()
            .enumerate()
            .skip(start)
            .take(VISIBLE)
        {
            let selected = index == self.selected;
            let label: Element<'_, Message> = if self.picking_command() {
                row![
                    text(COMPACT).size(LABEL_SIZE),
                    ellipsized_text(
                        "Compact conversation context.",
                        LABEL_SIZE - 1.,
                        Some(colors.muted)
                    )
                ]
                .align_y(iced::Center)
                .spacing(8)
                .into()
            } else if self.picking_skill() {
                let skill = &self.catalog.skills[self.skill_rows[index]];
                let (icon, scope) = if skill.personal {
                    (Icon::User, "Personal skill")
                } else {
                    (Icon::FolderOpen, "Repo skill")
                };
                row![
                    icons::tip(icon.view(14.), scope),
                    shrinking_ellipsized_text(path, LABEL_SIZE, None),
                    ellipsized_text(&skill.description, LABEL_SIZE - 1., Some(colors.muted)),
                ]
                .align_y(iced::Center)
                .spacing(8)
                .into()
            } else {
                ellipsized_text(path, LABEL_SIZE, None)
            };
            rows = rows.push(
                theme::button(label)
                    .padding(ROW_PADDING)
                    .style(move |theme, status| theme::completion_item(theme, status, selected))
                    .on_press(Message::Accept {
                        request: self.request,
                        generation: self.response.generation,
                        path: Some(path.clone()),
                    }),
            );
        }
        let status = if !self.response.status.is_empty() {
            Some(self.response.status.as_str())
        } else if self.response.phase != SearchPhase::Pending && self.response.paths.is_empty() {
            Some(if self.picking_skill() {
                "No matching skills"
            } else {
                "No matching files"
            })
        } else {
            None
        };
        if let Some(status) = status {
            rows = rows.push(
                container(text(status).size(LABEL_SIZE).style(theme::muted)).padding(ROW_PADDING),
            );
        }
        let mut panel = row![rows].spacing(4);
        if !self.picking_command() {
            let refresh = icons::tip(
                theme::button(
                    Icon::RefreshCw.spinning(12., self.response.phase != SearchPhase::Complete),
                )
                .padding(4)
                .style(theme::text_button)
                .on_press(Message::Refresh),
                if self.picking_skill() {
                    "Refresh skills"
                } else {
                    "Refresh workspace files"
                },
            );
            panel = panel.push(refresh);
        }
        container(panel)
            .padding(INSET)
            .width(Fill)
            .style(theme::card)
            .into()
    }
}
#[derive(Clone, Hash)]
struct SkillLoad {
    epoch: u64,
    root: PathBuf,
}
fn skill_events(load: &SkillLoad) -> impl iced::futures::Stream<Item = Message> + use<> {
    let load = load.clone();
    iced::futures::stream::once(async move {
        let result = tokio::task::spawn_blocking(move || skills::discover(&load.root))
            .await
            .expect("skill discovery worker")
            .map_err(|e| format!("Could not discover skills: {e:#}"));
        Message::Skills(load.epoch, result)
    })
}
#[derive(Clone)]
struct Events(Arc<Service>);
impl PartialEq for Events {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}
impl Eq for Events {}
impl Hash for Events {
    fn hash<H: Hasher>(&self, state: &mut H) {
        Arc::as_ptr(&self.0).hash(state);
    }
}
fn events(events: &Events) -> impl iced::futures::Stream<Item = Message> + use<> {
    let mut receiver = events.0.subscribe();
    iced::stream::channel(1, async move |mut output| {
        loop {
            let response = receiver.borrow_and_update().clone();
            if output.send(Message::Results(response)).await.is_err() {
                break;
            }
            if receiver.changed().await.is_err() {
                break;
            }
        }
    })
}

pub type SkillSpans = HashMap<usize, Vec<(Range<usize>, bool)>>;

pub struct SkillHighlight {
    spans: Arc<SkillSpans>,
    line: usize,
}

impl iced::advanced::text::Highlighter for SkillHighlight {
    type Settings = Arc<SkillSpans>;
    type Highlight = bool;
    type Iterator<'a> = std::iter::Cloned<std::slice::Iter<'a, (Range<usize>, bool)>>;

    fn new(spans: &Self::Settings) -> Self {
        Self {
            spans: spans.clone(),
            line: 0,
        }
    }
    fn update(&mut self, settings: &Self::Settings) {
        *self = Self::new(settings);
    }
    fn change_line(&mut self, line: usize) {
        self.line = self.line.min(line);
    }
    fn current_line(&self) -> usize {
        self.line
    }
    fn highlight_line(&mut self, _: &str) -> Self::Iterator<'_> {
        let spans = self.spans.get(&self.line);
        self.line += 1;
        spans.map_or(&[][..], Vec::as_slice).iter().cloned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn skill_completion_and_highlighting_use_the_visible_identifier() {
        use iced::{advanced::text::Highlighter, futures::StreamExt};
        use text_editor::{Action, Edit, Motion};
        async fn probe(picker: &mut Completion, editor: &mut text_editor::Content) {
            let load = SkillLoad {
                epoch: picker.skill_epoch,
                root: picker.service.as_ref().unwrap().root.clone(),
            };
            let message = Box::pin(skill_events(&load)).next().await.unwrap();
            picker.update(message, editor);
        }
        let root = tempfile::tempdir().unwrap();
        let cache = tempfile::tempdir().unwrap();
        for (dir, name) in [
            ("Work Flow", "fixture-shared"),
            ("other", "fixture-shared"),
            ("third", "fixture-unique"),
        ] {
            let folder = root.path().join(".agents/skills").join(dir);
            std::fs::create_dir_all(&folder).unwrap();
            std::fs::write(
                folder.join("SKILL.md"),
                format!("---\nname: {name}\ndescription: Test\n---\n{dir}"),
            )
            .unwrap();
        }
        let mut picker = Completion::default();
        picker
            .workspace(Some(("s".into(), root.path().into())), cache.path().into())
            .unwrap();
        let highlights = |picker: &Completion, editor: &text_editor::Content| {
            let mut highlighter = SkillHighlight::new(&picker.skill_spans);
            let mut highlights = Vec::new();
            for line in editor.lines() {
                highlights.extend(
                    highlighter
                        .highlight_line(&line.text)
                        .filter(|(_, matched)| *matched)
                        .map(|(range, _)| line.text[range].to_owned()),
                );
            }
            highlights
        };
        let mut editor = text_editor::Content::with_text("$fixture-uniqu");
        editor.perform(Action::Move(Motion::DocumentEnd));
        picker.edited(&editor);
        probe(&mut picker, &mut editor).await;
        assert!(highlights(&picker, &editor).is_empty());
        editor.perform(Action::Edit(Edit::Insert('e')));
        picker.edited(&editor);
        assert_eq!(highlights(&picker, &editor), ["$fixture-unique"]);
        assert!(picker.enter().is_none());
        editor.perform(Action::Edit(Edit::Insert('x')));
        picker.edited(&editor);
        assert!(highlights(&picker, &editor).is_empty());

        let mut editor = text_editor::Content::with_text("λ $fixture-shared");
        editor.perform(Action::Move(Motion::DocumentEnd));
        picker.edited(&editor);
        probe(&mut picker, &mut editor).await;
        assert!(picker.is_open());
        editor.perform(Action::Edit(Edit::Insert(' ')));
        picker.edited(&editor);
        assert!(!picker.is_open());
        assert!(highlights(&picker, &editor).is_empty());

        editor.perform(Action::Edit(Edit::Paste(Arc::new(r#"$"Work Fl"#.into()))));
        picker.edited(&editor);
        probe(&mut picker, &mut editor).await;
        assert!(picker.update(picker.accept_selected(), &mut editor));
        assert_eq!(
            editor.text(),
            r#"λ $fixture-shared $"Work Flow/fixture-shared""#
        );
        assert_eq!(
            highlights(&picker, &editor),
            [r#"$"Work Flow/fixture-shared""#]
        );
        assert!(!picker.is_open());

        let mut example = text_editor::Content::with_text(
            "```sh\n$fixture-unique\n```\n[see $fixture-unique](url)\nλ $fixture-unique",
        );
        let mut cursor = example.cursor();
        cursor.position.line = 1;
        cursor.position.column = 1;
        example.move_to(cursor);
        picker.edited(&example);
        assert!(!picker.is_open());
        assert_eq!(highlights(&picker, &example), ["$fixture-unique"]);
    }
    #[tokio::test]
    async fn reentering_an_exact_file_tag_stays_closed_until_the_path_changes() {
        let root = tempfile::tempdir().unwrap();
        let cache = tempfile::tempdir().unwrap();
        std::fs::write(root.path().join("README.md"), "").unwrap();
        for n in 0..radar_core::file_index::RESULTS {
            std::fs::write(root.path().join(format!("{n}.txt")), "").unwrap();
        }
        let mut picker = Completion::default();
        picker
            .workspace(Some(("s".into(), root.path().into())), cache.path().into())
            .unwrap();
        let mut responses = picker.service.as_ref().unwrap().subscribe();
        let mut settle = async |picker: &mut Completion, editor: &mut text_editor::Content| {
            let response = responses
                .wait_for(|r| r.request == picker.request && r.phase != SearchPhase::Pending)
                .await
                .unwrap()
                .clone();
            picker.update(Message::Results(response), editor);
        };

        let mut editor = text_editor::Content::with_text("see @README.md ");
        let mut cursor = editor.cursor();
        cursor.position.column = editor.text().len();
        editor.move_to(cursor);
        editor.perform(text_editor::Action::Edit(text_editor::Edit::Backspace));
        picker.edited(&editor);
        assert!(!picker.is_open());
        settle(&mut picker, &mut editor).await;
        assert!(!picker.is_open());

        cursor.position.column = "see @".len();
        editor.move_to(cursor);
        picker.edited(&editor);
        assert!(!picker.is_open());
        settle(&mut picker, &mut editor).await;
        assert!(!picker.is_open());

        cursor.position.column = editor.text().len();
        editor.move_to(cursor);
        editor.perform(text_editor::Action::Edit(text_editor::Edit::Backspace));
        assert_eq!(editor.text(), "see @README.m");
        picker.edited(&editor);
        settle(&mut picker, &mut editor).await;
        assert!(picker.is_open());
        assert!(picker.update(picker.accept_selected(), &mut editor));
        assert_eq!(editor.text(), "see @README.md");

        picker
            .workspace(
                Some(("second".into(), root.path().into())),
                cache.path().into(),
            )
            .unwrap();
        editor.perform(text_editor::Action::Edit(text_editor::Edit::Backspace));
        picker.edited(&editor);
        settle(&mut picker, &mut editor).await;
        assert!(picker.is_open());
        picker.workspace(None, cache.path().into()).unwrap();
        while responses.changed().await.is_ok() {}
    }

    #[test]
    fn completion_replaces_whole_quoted_token_and_rejects_stale_results() {
        let root = tempfile::tempdir().unwrap();
        let cache = tempfile::tempdir().unwrap();
        let mut c = Completion::default();
        c.workspace(Some(("s".into(), root.path().into())), cache.path().into())
            .unwrap();
        let mut editor = text_editor::Content::with_text("before @\"some file\" after");
        let mut cursor = editor.cursor();
        cursor.position.column = 13;
        editor.move_to(cursor);
        c.edited(&editor);
        assert!(!c.is_open());
        c.update(
            Message::Results(Response {
                request: c.request - 1,
                paths: vec!["@wrong".into()],
                ..Response::default()
            }),
            &mut editor,
        );
        assert!(c.response.paths.is_empty());
        c.update(
            Message::Results(Response {
                request: c.request,
                ..Response::default()
            }),
            &mut editor,
        );
        assert!(c.is_open());
        assert!(c.enter().is_none());
        c.update(
            Message::Results(Response {
                request: c.request,
                paths: vec!["@\"some replacement\"".into()],
                ..Response::default()
            }),
            &mut editor,
        );
        assert!(matches!(c.enter(), Some(Message::Accept { .. })));
        c.update(
            Message::Results(Response {
                request: c.request,
                phase: SearchPhase::Pending,
                ..Response::default()
            }),
            &mut editor,
        );
        assert!(
            matches!(c.enter(), Some(Message::PendingEnter)),
            "a retained match is not a confirmed result for this keypress"
        );
        let stale = c.accept_selected();
        c.update(
            Message::Results(Response {
                request: c.request,
                generation: c.response.generation + 1,
                phase: SearchPhase::Partial,
                paths: vec!["@wrong".into(), "@\"some replacement\"".into()],
                ..Response::default()
            }),
            &mut editor,
        );
        assert!(!c.update(stale, &mut editor));
        assert_eq!(editor.text(), "before @\"some file\" after");
        assert!(c.update(c.accept_selected(), &mut editor));
        assert_eq!(editor.text(), "before @\"some replacement\" after");
        assert!(!c.is_open());
        c.edited(&editor);
        assert!(!c.is_open());
        let mut editor = text_editor::Content::with_text("@");
        editor.perform(text_editor::Action::Move(text_editor::Motion::DocumentEnd));
        c.edited(&editor);
        c.update(
            Message::Results(Response {
                request: c.request,
                paths: vec!["@docs/reading.md".into(), "@README.md".into()],
                ..Response::default()
            }),
            &mut editor,
        );
        editor.perform(text_editor::Action::Edit(text_editor::Edit::Paste(
            Arc::new("rea".into()),
        )));
        c.edited(&editor);
        c.update(
            Message::Results(Response {
                request: c.request,
                paths: vec!["@README.md".into(), "@docs/reading.md".into()],
                ..Response::default()
            }),
            &mut editor,
        );
        let accept = c.enter().unwrap();
        assert!(
            matches!(&accept, Message::Accept { path: Some(path), .. } if path == "@README.md")
        );
        c.workspace(
            Some(("other".into(), root.path().into())),
            cache.path().into(),
        )
        .unwrap();
        assert!(!c.is_open());
        let mut draft = text_editor::Content::with_text("another draft");
        assert!(!c.update(accept, &mut draft));
        assert_eq!(draft.text(), "another draft");
    }
}
