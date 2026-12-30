use super::*;
use crate::attachments::{Clipboard, Input as Pasted};
use crate::ui::panels::{feedback_action, feedback_bar};
use iced::widget::column;
use std::collections::VecDeque;

#[derive(Clone, Debug)]
pub enum Action {
    Paste,
    Read(u64, Result<Pasted<Arc<Vec<u8>>>, String>),
    Added(u64, Result<(Tile, Option<String>), String>),
    Open(NoteImage),
    Copy(NoteImage),
    Delete(NoteImage),
    Deleted(u64, NoteImage, Result<(), String>),
    ToggleDetails,
    CopyDetails,
    Dismiss,
    Dismissed(u64, Result<(), String>),
    Reload,
    Reloaded(u64, Gallery),
}

#[derive(Clone, Debug)]
pub struct Tile(NoteImage, widget::image::Handle);

impl Tile {
    fn load(image: &NoteImage) -> anyhow::Result<Self> {
        image.original()?;
        let path = image.thumbnail();
        let bytes = radar_core::media::read(&path)?;
        let (preview, _) = radar_core::media::decode_image(&bytes)
            .with_context(|| format!("Read thumbnail {}", path.display()))?;
        let rgba = preview.into_rgba8();
        Ok(Self::new(image.clone(), rgba))
    }

    fn new(image: NoteImage, rgba: ::image::RgbaImage) -> Self {
        Self(
            image,
            widget::image::Handle::from_rgba(rgba.width(), rgba.height(), rgba.into_raw()),
        )
    }
}

#[derive(Clone, Debug, Default)]
pub struct Gallery {
    tiles: Vec<Tile>,
    issue: Option<Issue>,
}

#[derive(Clone, Debug)]
enum Issue {
    Directory(String),
    Unavailable {
        images: Vec<NoteImage>,
        details: String,
    },
}

impl Issue {
    fn details(&self) -> &str {
        match self {
            Self::Directory(details) | Self::Unavailable { details, .. } => details,
        }
    }
}

impl Gallery {
    fn blocked(&self) -> bool {
        matches!(self.issue, Some(Issue::Directory(_)))
    }

    pub(super) fn load(store: &Store, path: &Path) -> Self {
        let mut gallery = Self::default();
        match store.note_images(path) {
            Ok(images) => {
                let mut errors = Vec::new();
                let mut unavailable = Vec::new();
                for image in images {
                    match Tile::load(&image) {
                        Ok(tile) => gallery.tiles.push(tile),
                        Err(_) if image.warning_dismissed() => {}
                        Err(e) => {
                            unavailable.push(image);
                            errors.push(format!("{e:#}"));
                        }
                    }
                }
                if !errors.is_empty() {
                    gallery.issue = Some(Issue::Unavailable {
                        images: unavailable,
                        details: errors.join("\n\n"),
                    });
                }
            }
            Err(e) => gallery.issue = Some(Issue::Directory(format!("{e:#}"))),
        }
        gallery
    }
}

struct Paste {
    id: u64,
    after_paste: Vec<Input>,
    image: bool,
    clipboard: Option<Clipboard>,
}

#[derive(Default)]
pub(super) struct Strip {
    gallery: Gallery,
    show_details: bool,
    pub(super) confirm: Option<NoteImage>,
    reads: VecDeque<Paste>,
    reader: Option<iced::task::Handle>,
    adding: usize,
    modifying: bool,
    reloading: bool,
}

impl Strip {
    pub(super) fn reading(&self) -> bool {
        !self.reads.is_empty()
    }

    pub(super) fn text_paste_pending(&self) -> bool {
        self.reads.iter().any(|paste| !paste.image)
    }

    pub(super) fn busy(&self) -> bool {
        self.reading() || self.writing() || self.reloading
    }

    pub(super) fn writing(&self) -> bool {
        self.adding > 0 || self.modifying
    }

    pub(super) fn after_paste(&mut self) -> Option<&mut Vec<Input>> {
        self.reads
            .iter_mut()
            .rfind(|p| !p.image)
            .map(|p| &mut p.after_paste)
    }

    pub(super) fn cancel_reads(&mut self) -> impl Iterator<Item = Input> + use<> {
        self.reader = None;
        std::mem::take(&mut self.reads)
            .into_iter()
            .flat_map(|p| p.after_paste)
    }

    fn read_next(&mut self, path: PathBuf) -> Task<Message> {
        let Some(paste) = self.reads.front_mut() else {
            return Task::none();
        };
        let clipboard = paste.clipboard.take().expect("next queued paste");
        let id = paste.id;
        let (task, reader) = Task::future(async move {
            let result = clipboard
                .read_image_text()
                .await
                .map_err(|e| format!("Could not read clipboard for {}: {e:#}", path.display()));
            Message::Notes(super::Action::Images(path, Action::Read(id, result)))
        })
        .abortable();
        self.reader = Some(reader.abort_on_drop());
        task
    }

    pub(super) fn warning(
        &self,
        path: &Path,
        tint: Color,
        width: f32,
    ) -> Option<Element<'_, Message>> {
        let issue = self.gallery.issue.as_ref()?;
        let msg = |a| Message::Notes(super::Action::Images(path.into(), a));
        let icon = if self.reloading {
            Icon::LoaderCircle
        } else {
            Icon::CircleAlert
        };
        let (toggle, hint) = if self.show_details {
            (Icon::ChevronUp, "Hide error details")
        } else {
            (Icon::Info, "Show error details")
        };
        let compact = width < 330.;
        let title = match issue {
            Issue::Unavailable { images, .. } => match images.len() {
                n if compact => format!("{n} unavailable"),
                1 => "1 image unavailable".into(),
                n => format!("{n} images unavailable"),
            },
            Issue::Directory(_) => "Can’t load images".into(),
        };
        let mut line = row![
            icon.spinning(16., self.reloading),
            theme::primary_label(title)
                .size(if compact { 12 } else { 13 })
                .width(Fill),
            feedback_action(
                Icon::RefreshCw,
                "Retry images",
                (!self.busy()).then(|| msg(Action::Reload))
            ),
            feedback_action(toggle, hint, msg(Action::ToggleDetails)),
        ]
        .spacing(if compact { 4 } else { 8 })
        .align_y(iced::Center);
        if matches!(issue, Issue::Unavailable { .. }) {
            line = line.push(feedback_action(
                Icon::X,
                "Permanently dismiss for these images",
                (!self.busy()).then(|| msg(Action::Dismiss)),
            ));
        }
        let mut warning = column![feedback_bar(line, tint)].spacing(8);
        if self.show_details {
            warning = warning
                .push(
                    row![
                        text("Restore missing files or check permissions, then retry.")
                            .size(12)
                            .width(Fill),
                        feedback_action(Icon::Copy, "Copy error details", msg(Action::CopyDetails)),
                    ]
                    .align_y(iced::Center),
                )
                .push(
                    container(scroll(
                        text(issue.details())
                            .size(12)
                            .style(theme::muted)
                            .wrapping(text::Wrapping::WordOrGlyph),
                    ))
                    .max_height(130),
                );
        }
        Some(warning.padding([10, 12]).into())
    }

    pub(super) fn view<'a>(
        &'a self,
        path: &'a Path,
        copied: &HashMap<NoteImage, Instant>,
    ) -> Option<Element<'a, Message>> {
        const WIDTH: f32 = 96.;
        const PREVIEW_HEIGHT: f32 = 68.;
        const ACTION_HEIGHT: f32 = 26.;
        const GAP: f32 = 4.;
        let adding = self.adding > 0 || self.reads.iter().any(|p| p.image);
        if self.gallery.tiles.is_empty() && !adding {
            return None;
        }
        let msg = |a| Message::Notes(super::Action::Images(path.into(), a));
        let mut tiles = row![].spacing(8);
        for Tile(image, handle) in &self.gallery.tiles {
            let confirm = self.confirm.as_ref() == Some(image);
            let preview = theme::button(
                widget::image(handle.clone())
                    .width(WIDTH)
                    .height(PREVIEW_HEIGHT)
                    .content_fit(iced::ContentFit::Contain),
            )
            .padding(0)
            .style(theme::text_button)
            .on_press(msg(Action::Open(image.clone())));
            let (icon, tooltip) = if copied.contains_key(image) {
                (Icon::Check, "Copied")
            } else {
                (Icon::Copy, "Copy image")
            };
            let buttons = row![
                panel_tip(
                    theme::button(icon.view(16.))
                        .height(ACTION_HEIGHT)
                        .style(secondary)
                        .on_press(msg(Action::Copy(image.clone()))),
                    tooltip,
                    widget::tooltip::Position::Top
                ),
                panel_tip(
                    theme::button(Icon::Trash2.view(16.))
                        .height(ACTION_HEIGHT)
                        .style(if confirm {
                            theme::danger
                        } else {
                            theme::panel_secondary
                        })
                        .on_press_maybe(
                            (!self.busy() && !self.gallery.blocked())
                                .then(|| msg(Action::Delete(image.clone())))
                        ),
                    if confirm { "Confirm" } else { "Delete image" },
                    widget::tooltip::Position::Top
                ),
            ]
            .spacing(4);
            tiles = tiles.push(column![preview, buttons].spacing(GAP).align_x(iced::Center));
        }
        if adding {
            tiles = tiles.push(
                column![
                    container(Icon::LoaderCircle.spinning(18., true))
                        .center_x(WIDTH)
                        .center_y(PREVIEW_HEIGHT)
                        .style(theme::panel_card),
                    space().height(ACTION_HEIGHT),
                ]
                .spacing(GAP),
            );
        }
        Some(
            container(crate::scrollbar::horizontal(
                tiles.padding(iced::Padding::ZERO.bottom(crate::scrollbar::GUTTER)),
            ))
            .padding(6)
            .into(),
        )
    }
}

impl App {
    pub(super) fn load_note_images(&mut self, path: PathBuf, generation: u64) -> Task<Message> {
        self.notes
            .notes
            .get_mut(&path)
            .expect("note to load")
            .images
            .reloading = true;
        let store = self
            .harness
            .as_ref()
            .expect("selected project")
            .store
            .clone();
        self.io.run_in([Lane::NoteImages(path.clone())], move || {
            let gallery = Gallery::load(&store, &path);
            Message::Notes(super::Action::Images(
                path,
                Action::Reloaded(generation, gallery),
            ))
        })
    }

    pub(super) fn note_image_action(&mut self, path: PathBuf, action: Action) -> Task<Message> {
        let interactive = self.notes.active.as_ref() == Some(&path) && self.notes_editable();
        let pending = self
            .notes
            .notes
            .values()
            .map(|n| n.images.reads.len() + n.images.adding)
            .sum::<usize>();
        let Some(note) = self.notes.notes.get_mut(&path) else {
            return Task::none();
        };
        let generation = note.generation;
        let strip = &mut note.images;
        match action {
            Action::Read(id, result) => {
                if strip.reads.front().is_none_or(|paste| paste.id != id) {
                    return Task::none();
                }
                let paste = strip.reads.pop_front().unwrap();
                strip.reader = None;
                self.tasks.push(strip.read_next(path.clone()));
                match result {
                    Ok(Pasted::Text(text)) => {
                        self.edit_note(
                            &path,
                            Input::Editor(text_editor::Action::Edit(text_editor::Edit::Paste(
                                Arc::new(text),
                            ))),
                        );
                    }
                    Ok(Pasted::Attachment(_)) if strip.gallery.blocked() => {
                        self.notice = Some((
                            "Image not pasted. Retry loading the note images first.".into(),
                            Instant::now(),
                        ));
                    }
                    Ok(Pasted::Attachment(bytes)) => {
                        strip.adding += 1;
                        let store = self.harness.as_ref().unwrap().store.clone();
                        return self.io.run_in([Lane::NoteImages(path.clone())], move || {
                            let result = store.paste_note_image(&path, &bytes).map(|published| {
                                let warning = published.synced.err().map(|e| format!("Note image added, but directory sync failed: {e}. It may not survive a crash."));
                                (Tile::new(published.image, published.preview), warning)
                            }).map_err(|e| format!("Could not add the note image: {e:#}"));
                            Message::Notes(super::Action::Images(path, Action::Added(generation, result)))
                        });
                    }
                    Ok(Pasted::Empty) => {}
                    Err(error) => self.error = Some(error),
                }
                for edit in paste.after_paste {
                    self.edit_note(&path, edit);
                }
            }
            Action::Added(owner, result) if owner == generation => {
                strip.adding -= 1;
                match result {
                    Ok((tile, warning)) => {
                        strip.gallery.tiles.push(tile);
                        if let Some(warning) = warning {
                            self.error = Some(warning);
                            self.close_requested = false;
                        }
                    }
                    Err(e) => {
                        self.error = Some(e);
                        self.close_requested = false;
                    }
                }
            }
            Action::Deleted(owner, image, result) if owner == generation => {
                strip.modifying = false;
                match result {
                    Ok(()) => strip.gallery.tiles.retain(|Tile(i, _)| i != &image),
                    Err(e) => {
                        self.error = Some(e);
                        self.close_requested = false;
                    }
                }
            }
            Action::Dismissed(owner, result) if owner == generation => {
                strip.modifying = false;
                if let Err(error) = result {
                    self.error = Some(error);
                    self.close_requested = false;
                    return self.load_note_images(path, generation);
                }
                strip.gallery.issue = None;
                strip.show_details = false;
            }
            Action::Reloaded(owner, gallery) if owner == generation => {
                strip.reloading = false;
                strip.show_details &= gallery.issue.is_some();
                strip.gallery = gallery;
            }
            Action::Added(..)
            | Action::Deleted(..)
            | Action::Dismissed(..)
            | Action::Reloaded(..) => return Task::none(),
            _ if !interactive || matches!(note.status, Status::Loading | Status::LoadFailed(_)) => {
                return Task::none();
            }
            Action::Paste => {
                if pending >= 2 {
                    self.notice = Some((
                        "Paste in progress. Try again shortly.".into(),
                        Instant::now(),
                    ));
                    return Task::none();
                }
                let clipboard = match Clipboard::capture(None, true) {
                    Ok(value) => value,
                    Err(e) => {
                        self.error = Some(format!("Could not paste: {e}"));
                        return Task::none();
                    }
                };
                let image = clipboard.attachment;
                if image && strip.reloading {
                    self.notice = Some((
                        "Loading note images; paste again when ready.".into(),
                        Instant::now(),
                    ));
                    return Task::none();
                }
                strip.confirm = None;
                self.notes.paste_id += 1;
                strip.reads.push_back(Paste {
                    id: self.notes.paste_id,
                    after_paste: Vec::new(),
                    image,
                    clipboard: Some(clipboard),
                });
                if strip.reads.len() == 1 {
                    return strip.read_next(path);
                }
            }
            Action::Open(image) => {
                strip.confirm = None;
                let original = image.original_path();
                self.modal = Some(Modal::NoteImage(original.clone()));
                return self.image_view.open(original).map(Message::Image);
            }
            Action::Copy(image) => {
                strip.confirm = None;
                match image.original().and_then(|(mime, file)| {
                    Ok(winit::platform::wayland::copy_clipboard_file(mime, file)?)
                }) {
                    Ok(()) => {
                        let (until, timeout) = copy_feedback_timer();
                        self.notes.copied_images.insert(image, until);
                        return timeout;
                    }
                    Err(e) => self.error = Some(format!("Could not copy note image: {e:#}")),
                }
            }
            Action::Delete(image) => {
                if strip.busy() || strip.gallery.blocked() {
                    return Task::none();
                }
                if strip.confirm.as_ref() != Some(&image) {
                    strip.confirm = Some(image);
                    return Task::none();
                }
                strip.confirm = None;
                strip.modifying = true;
                return self.io.run_in([Lane::NoteImages(path.clone())], move || {
                    let result = image
                        .delete()
                        .map_err(|e| format!("Could not finish deleting the note image: {e:#}"));
                    Message::Notes(super::Action::Images(
                        path,
                        Action::Deleted(generation, image, result),
                    ))
                });
            }
            Action::ToggleDetails => strip.show_details = !strip.show_details,
            Action::CopyDetails => {
                if let Some(issue) = &strip.gallery.issue {
                    return iced::clipboard::write(issue.details().to_owned());
                }
            }
            Action::Dismiss => {
                if strip.busy() {
                    return Task::none();
                }
                let Some(Issue::Unavailable { images, .. }) = &strip.gallery.issue else {
                    return Task::none();
                };
                let images = images.clone();
                strip.confirm = None;
                strip.modifying = true;
                return self.io.run_in([Lane::NoteImages(path.clone())], move || {
                    let mut result = Ok(());
                    for image in images {
                        if let Err(e) = image.dismiss_warning() {
                            result = Err(storage_error(
                                "Couldn’t dismiss all image warnings. Check disk space and permissions, then retry.",
                                e,
                            ));
                        }
                    }
                    Message::Notes(super::Action::Images(
                        path,
                        Action::Dismissed(generation, result),
                    ))
                });
            }
            Action::Reload => {
                if strip.busy() {
                    return Task::none();
                }
                strip.confirm = None;
                return self.load_note_images(path, generation);
            }
        }
        if self.notes.active.as_ref() != Some(&path) {
            self.finish_inactive_note(&path);
        }
        Task::none()
    }
}

#[cfg(test)]
mod tests {
    use super::super::Action as Notes;
    use super::*;
    use crate::ui::tests::{app, dispatch, footer_key};

    #[tokio::test]
    async fn delayed_pastes_keep_edits_in_order_after_switching_projects() {
        let mut app = app();
        let path = app.smoke_dir.clone().unwrap();
        let other = path.join("other");
        let store = app.harness.as_ref().unwrap().store.clone();
        store.save_project_note(&path, "suffix").unwrap();
        store.save_project_note(&other, "separate").unwrap();
        app.spellcheck = spellcheck::tests::pair(&path, "fixture", "1\nseparate\n");
        app.catalog.settings.spellcheck.enabled = true;
        app.catalog.settings.spellcheck.language = "fixture".into();
        dispatch(&mut app, Message::Create(path.clone())).await;
        dispatch(&mut app, Message::Notes(Notes::Toggle)).await;
        crate::ui::tests::redraw_editors(&mut app, None).await;
        let img = |action| Message::Notes(Notes::Images(path.clone(), action));
        let _first = app.update(img(Action::Paste));
        let first = app.notes.paste_id;
        let target = spellcheck::Target {
            revision: app.spellcheck.notes.revision(),
            mark: app.spellcheck.notes.marks[0].clone(),
        };
        dispatch(&mut app, Message::SpellingMenu(target, iced::Point::ORIGIN)).await;
        assert!(app.context_menu.is_none());
        let _second = app.update(img(Action::Paste));
        let second = app.notes.paste_id;
        dispatch(
            &mut app,
            Message::Notes(Notes::Edit(
                path.clone(),
                Input::Editor(text_editor::Action::Edit(text_editor::Edit::Insert('!'))),
            )),
        )
        .await;
        dispatch(
            &mut app,
            Message::Notes(Notes::Edit(
                path.clone(),
                Input::Editor(text_editor::Action::SelectAll),
            )),
        )
        .await;
        dispatch(&mut app, Message::Create(other.clone())).await;
        assert_eq!(app.notes.notes[&other].content.text(), "separate");
        let next = app.update(img(Action::Read(first, Ok(Pasted::Text("one".into())))));
        dispatch(
            &mut app,
            img(Action::Read(second, Ok(Pasted::Text("two".into())))),
        )
        .await;
        crate::ui::tests::drain(&mut app, next).await;
        assert_eq!(store.load_project_note(&path).unwrap(), "onetwo!suffix");
        assert_eq!(app.notes.notes[&other].content.text(), "separate");
        assert!(app.spellcheck.notes.marks.is_empty());
    }

    #[tokio::test]
    async fn image_publication_preserves_placeholder_size_and_reports_copy_errors_immediately() {
        use iced::advanced::{layout, widget::Tree};
        let mut app = app();
        let path = app.smoke_dir.clone().unwrap();
        dispatch(&mut app, Message::Create(path.clone())).await;
        dispatch(&mut app, Message::Notes(Notes::Toggle)).await;
        let action = |a| Message::Notes(Notes::Images(path.clone(), a));
        let renderer = crate::test_renderer::new(16.);
        let size = |app: &App| {
            let mut strip = app.notes.notes[&path]
                .images
                .view(&path, &app.notes.copied_images)?;
            let mut tree = Tree::new(strip.as_widget());
            Some(
                strip
                    .as_widget_mut()
                    .layout(
                        &mut tree,
                        &renderer,
                        &layout::Limits::new(Size::ZERO, Size::new(300., 600.)),
                    )
                    .size(),
            )
        };
        let _native = app.update(action(Action::Paste));
        assert!(
            size(&app).is_none(),
            "no image tile for an empty/text offer"
        );
        let bytes = include_bytes!("../../fixtures/media.png").to_vec();
        let write = app.update(action(Action::Read(
            app.notes.paste_id,
            Ok(Pasted::Attachment(Arc::new(bytes))),
        )));
        let placeholder = size(&app).expect("image being published");
        crate::ui::tests::drain(&mut app, write).await;
        assert_eq!(size(&app), Some(placeholder));
        let image = app.notes.notes[&path].images.gallery.tiles[0].0.clone();
        dispatch(&mut app, action(Action::Delete(image.clone()))).await;
        assert_eq!(
            size(&app),
            Some(placeholder),
            "confirmation must not move the editor"
        );
        std::fs::remove_file(image.original_path()).unwrap();
        let _ = app.update(action(Action::Copy(image.clone())));
        assert!(!app.notes.copied_images.contains_key(&image));
        assert!(app.error.is_some(), "copy must not wait for a storage job");
    }

    #[tokio::test]
    async fn retrying_a_damaged_strip_preserves_text_edits_and_healthy_tiles() {
        let mut app = app();
        let path = app.smoke_dir.clone().unwrap();
        let store = app.harness.as_ref().unwrap().store.clone();
        let paste = || {
            let published = store
                .paste_note_image(&path, include_bytes!("../../fixtures/media.png"))
                .unwrap();
            published.synced.unwrap();
            published.image
        };
        let good = paste();
        let original = paste().original_path();
        let thumbnail = paste().thumbnail();
        std::fs::remove_file(&original).unwrap();
        std::fs::remove_file(&thumbnail).unwrap();
        dispatch(&mut app, Message::Create(path.clone())).await;
        dispatch(&mut app, Message::Notes(Notes::Toggle)).await;
        let action = |a| Message::Notes(Notes::Images(path.clone(), a));
        let details = crate::ui::tests::copied_text(app.update(action(Action::CopyDetails))).await;
        assert!(details.contains(original.to_str().unwrap()));
        assert!(details.contains(thumbnail.to_str().unwrap()));
        assert_eq!(app.notes.notes[&path].images.gallery.tiles[0].0, good);
        assert_eq!(app.notes.notes[&path].images.gallery.tiles.len(), 1);
        dispatch(
            &mut app,
            Message::Notes(Notes::Edit(
                path.clone(),
                Input::Editor(text_editor::Action::Edit(text_editor::Edit::Insert('x'))),
            )),
        )
        .await;
        std::fs::copy(good.original_path(), &original).unwrap();
        dispatch(&mut app, action(Action::Reload)).await;
        let details = crate::ui::tests::copied_text(app.update(action(Action::CopyDetails))).await;
        assert!(!details.contains(original.to_str().unwrap()));
        assert!(details.contains(thumbnail.to_str().unwrap()));
        std::fs::copy(good.thumbnail(), thumbnail).unwrap();
        dispatch(&mut app, action(Action::Reload)).await;
        assert!(app.notes.notes[&path].images.gallery.issue.is_none());
        assert_eq!(app.notes.notes[&path].content.text(), "x");
        assert_eq!(app.notes.notes[&path].images.gallery.tiles.len(), 3);
    }

    #[tokio::test]
    async fn image_edits_and_permanent_dismissal_with_a_damaged_gallery() {
        let mut app = app();
        let path = app.smoke_dir.clone().unwrap();
        let store = app.harness.as_ref().unwrap().store.clone();
        let bytes = include_bytes!("../../fixtures/media.png");
        let damaged = store.paste_note_image(&path, bytes).unwrap();
        damaged.synced.unwrap();
        std::fs::remove_file(damaged.image.original_path()).unwrap();
        dispatch(&mut app, Message::Create(path.clone())).await;
        dispatch(&mut app, Message::Notes(Notes::Toggle)).await;
        let action = |a| Message::Notes(Notes::Images(path.clone(), a));
        let paste = |app: &mut App| {
            let _native = app.update(action(Action::Paste));
            action(Action::Read(
                app.notes.paste_id,
                Ok(Pasted::Attachment(Arc::new(bytes.to_vec()))),
            ))
        };
        let message = paste(&mut app);
        dispatch(&mut app, message).await;
        let added = app.notes.notes[&path].images.gallery.tiles[0].0.clone();
        dispatch(&mut app, action(Action::Delete(added.clone()))).await;
        dispatch(&mut app, action(Action::Delete(added.clone()))).await;
        assert!(!added.original_path().exists());
        assert!(app.notes.notes[&path].images.gallery.issue.is_some());

        dispatch(&mut app, action(Action::Dismiss)).await;
        assert!(app.notes.notes[&path].images.gallery.issue.is_none());
        assert!(Gallery::load(&store, &path).issue.is_none());
        assert!(damaged.image.thumbnail().is_file());

        let other = store.paste_note_image(&path, bytes).unwrap();
        other.synced.unwrap();
        std::fs::remove_file(other.image.thumbnail()).unwrap();
        let gallery = Gallery::load(&store, &path);
        assert!(
            matches!(gallery.issue, Some(Issue::Unavailable { images, .. }) if images == [other.image])
        );
        std::fs::write(damaged.image.original_path(), bytes).unwrap();
        assert_eq!(Gallery::load(&store, &path).tiles[0].0, damaged.image);

        let generation = app.notes.active_note().unwrap().1;
        let unavailable = Gallery {
            issue: Some(Issue::Directory("Permission denied".into())),
            ..Gallery::default()
        };
        dispatch(&mut app, action(Action::Reloaded(generation, unavailable))).await;
        dispatch(&mut app, action(Action::Dismiss)).await;
        let message = paste(&mut app);
        dispatch(&mut app, message).await;
        assert_eq!(store.note_images(&path).unwrap().len(), 2);
    }

    #[tokio::test]
    async fn deleting_a_note_image_requires_confirmation() {
        let mut app = app();
        let path = app.smoke_dir.clone().unwrap();
        let store = app.harness.as_ref().unwrap().store.clone();
        let radar_core::store::PublishedImage { image, synced, .. } = store
            .paste_note_image(&path, include_bytes!("../../fixtures/media.png"))
            .unwrap();
        synced.unwrap();
        dispatch(&mut app, Message::Create(path.clone())).await;
        dispatch(&mut app, Message::Notes(super::super::Action::Toggle)).await;
        let action = |a| Message::Notes(super::super::Action::Images(path.clone(), a));
        dispatch(&mut app, action(Action::Delete(image.clone()))).await;
        assert!(image.thumbnail().exists());
        dispatch(&mut app, footer_key(keyboard::key::Named::Escape)).await;
        assert!(app.right_panel == Some(RightPanel::Notes));
        dispatch(&mut app, action(Action::Delete(image.clone()))).await;
        assert!(
            image.thumbnail().exists(),
            "Escape disarmed the first click"
        );
        dispatch(&mut app, action(Action::Open(image.clone()))).await;
        assert!(
            matches!(&app.modal, Some(Modal::NoteImage(path)) if *path == image.original_path())
        );
        dispatch(&mut app, Message::Dismiss).await;
        assert!(image.thumbnail().exists());
        dispatch(&mut app, action(Action::Delete(image.clone()))).await;
        assert!(image.thumbnail().exists());
        dispatch(&mut app, action(Action::Delete(image.clone()))).await;
        assert!(!image.thumbnail().exists());
        assert!(store.note_images(&path).unwrap().is_empty());
    }
}
