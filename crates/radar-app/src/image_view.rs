mod gallery;
pub use gallery::Gallery;

use crate::gif;
use crate::icons::{Icon, tip as icon_tip};
use crate::ui::ImageTarget;
use crate::{recent_previews::RecentPreviews, theme};
use iced::{
    Element, Rectangle, Size, Subscription, Task,
    widget::{column, container, hover, image, mouse_area, row, text},
};
use radar_core::{
    chat_attachment::ChatAttachment,
    media::{self, Media},
    recording::Recording,
};
use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::{
        Arc, LazyLock, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

#[derive(Clone, Debug)]
pub enum Message {
    Thumbnail(PathBuf, Option<Result<image::Handle, String>>),
    Frame(u64, Result<gif::Ready, String>),
    Toggle,
    Tick(Instant),
}
#[derive(Default)]
pub struct Viewer {
    thumbnails: HashMap<PathBuf, Result<image::Handle, String>>,
    pending: HashSet<PathBuf>,
    picture: Option<gif::Ready>,
    playback: Option<iced::task::Handle>,
    error: Option<String>,
    wanted: Arc<Mutex<HashSet<PathBuf>>>,
    generation: u64,
    cancel: Arc<AtomicBool>,
    transition: Option<Transition>,
}
pub(crate) static DECODERS: LazyLock<Arc<tokio::sync::Semaphore>> =
    LazyLock::new(|| Arc::new(tokio::sync::Semaphore::new(2)));
fn handle(rgba: ::image::RgbaImage) -> image::Handle {
    image::Handle::from_rgba(rgba.width(), rgba.height(), rgba.into_raw())
}

pub(crate) fn fitted_handle(image: ::image::DynamicImage, side: u32) -> image::Handle {
    let image = if image.width().max(image.height()) > side {
        image.thumbnail(side, side)
    } else {
        image
    };
    handle(image.into_rgba8())
}

fn raster(bytes: Arc<Vec<u8>>, cancel: &AtomicBool) -> anyhow::Result<gif::Frames> {
    if ::image::guess_format(&bytes).ok() == Some(::image::ImageFormat::Gif) {
        return gif::Frames::decode(bytes, cancel, None);
    }
    let (image, _) = media::decode_image(&bytes)?;
    Ok(gif::Frames::still(handle(image.into_rgba8())))
}
const ZOOM_DURATION: Duration = Duration::from_millis(250);
const GIF_CONTROLS_HEIGHT: f32 = 40.;

struct Motion {
    started: Instant,
    from: f32,
    to: f32,
}
struct Transition {
    source: crate::image_transition::Source,
    natural: Size,
    controls: f32,
    controls_motion: Option<Motion>,
    return_to_source: bool,
    close_from: f32,
    amount: f32,
    motion: Option<Motion>,
    closing: bool,
}
impl Drop for Transition {
    fn drop(&mut self) {
        self.source.hide(false);
    }
}

impl Transition {
    fn advance(&mut self, now: Instant) {
        for (value, motion) in [
            (&mut self.amount, &mut self.motion),
            (&mut self.controls, &mut self.controls_motion),
        ] {
            if let Some(current) = motion {
                let duration = ZOOM_DURATION.as_secs_f32() * (current.to - current.from).abs();
                let t = (now.saturating_duration_since(current.started).as_secs_f32() / duration)
                    .min(1.);
                let eased = 1. - (1. - t).powi(3);
                *value = current.from + (current.to - current.from) * eased;
                if t >= 1. {
                    *motion = None;
                }
            }
        }
    }
    fn animating(&self) -> bool {
        self.motion.is_some() || self.controls_motion.is_some()
    }
}

fn modal_bounds(natural: Size, window: Size, controls: f32) -> Rectangle {
    let scale = ((window.width - 2. * MODAL_MARGIN).max(1.) / natural.width)
        .min((window.height - 2. * MODAL_MARGIN - controls).max(1.) / natural.height)
        .min(1.);
    let size = natural * scale;
    Rectangle::new(
        iced::Point::new(
            (window.width - size.width) / 2.,
            (window.height - size.height - controls) / 2.,
        ),
        size,
    )
}

const MODAL_MARGIN: f32 = 24.;
const INFO_PADDING: f32 = 8.;
const INFO_TITLE_SIZE: f32 = 14.;
const INFO_DETAIL_SIZE: f32 = 12.;
const INFO_LINE_SPACING: f32 = 2.;
pub(crate) const ATTACHMENT_SIDE: f32 = 72.;

fn file_icon(name: &str, mime: Option<&str>) -> Icon {
    let mime = mime
        .unwrap_or("")
        .split(';')
        .next()
        .unwrap()
        .trim()
        .to_ascii_lowercase();
    let kind = mime.split('/').next().unwrap();
    match kind {
        "video" => return Icon::Clapperboard,
        "audio" => return Icon::Music,
        "image" => return Icon::Image,
        _ => {}
    }
    let ext = Path::new(name)
        .extension()
        .and_then(|ext| ext.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    match crate::attachments::file_extension(&mime).unwrap_or(&ext) {
        "mp4" | "m4v" | "mov" | "webm" | "mkv" | "avi" | "mpeg" | "mpg" | "ogv" => {
            Icon::Clapperboard
        }
        "mp3" | "m4a" | "wav" | "flac" | "aac" | "ogg" | "opus" | "aiff" => Icon::Music,
        "pdf" | "txt" | "md" | "rtf" | "doc" | "docx" | "odt" | "epub" => Icon::FileText,
        "csv" | "tsv" | "xls" | "xlsx" | "ods" => Icon::Sheet,
        "ppt" | "pptx" | "odp" => Icon::Presentation,
        "zip" | "tar" | "gz" | "bz2" | "xz" | "7z" | "rar" => Icon::Archive,
        "rs" | "py" | "js" | "jsx" | "ts" | "tsx" | "c" | "cpp" | "h" | "java" | "go" | "sh"
        | "css" | "html" | "json" | "xml" | "yaml" | "yml" | "toml" => Icon::FileCode,
        "png" | "jpg" | "jpeg" | "webp" | "gif" | "svg" | "heic" | "avif" | "bmp" | "tif"
        | "tiff" | "ico" => Icon::Image,
        _ if kind == "text" => Icon::FileText,
        _ => Icon::File,
    }
}

fn recording_caption(mut caption: String, recording: Option<&Recording>) -> String {
    match recording {
        Some(Recording::Audio { .. }) => caption.push_str(" · Native audio on Astra"),
        Some(Recording::LocalOnly { reason }) => {
            caption.push_str(" · File only: ");
            caption.push_str(reason);
        }
        None => {}
    }
    caption
}

pub fn file_row(
    name: &str,
    mime: Option<&str>,
    recording: Option<&Recording>,
    caption: String,
    muted: iced::Color,
) -> Element<'static, crate::ui::Message> {
    row![
        file_icon(name, mime).colored(14., muted),
        text(recording_caption(caption, recording))
            .size(11)
            .color(muted)
    ]
    .spacing(5)
    .align_y(iced::Center)
    .into()
}

pub enum PendingAttachment {
    Adding,
    Queued,
}
impl PendingAttachment {
    pub fn view<'a>(self) -> Element<'a, crate::ui::Message> {
        let content = match self {
            Self::Adding => Icon::LoaderCircle.spinning(18., true),
            Self::Queued => column![Icon::Clock.view(18.), text("Queued").size(10)]
                .spacing(4)
                .align_x(iced::Center)
                .into(),
        };
        container(content)
            .center_x(ATTACHMENT_SIDE)
            .center_y(ATTACHMENT_SIDE)
            .style(theme::card)
            .into()
    }
}

const THUMBNAIL_MAX_WIDTH: f32 = 320.;
pub(crate) const THUMBNAIL_MAX_HEIGHT: f32 = 220.;

impl Viewer {
    pub fn prepare(&mut self, recent: &mut RecentPreviews, media: &[Media]) -> Task<Message> {
        let wanted: HashSet<_> = media.iter().filter_map(|m| m.thumbnail.clone()).collect();
        for (path, result) in self.thumbnails.extract_if(|path, _| !wanted.contains(path)) {
            if let Ok(handle) = result {
                recent.store_saved(path, handle);
            }
        }
        *self.wanted.lock().expect("wanted previews") = wanted.clone();
        let mut jobs = Vec::new();
        for path in wanted {
            if self.thumbnails.contains_key(&path) {
                continue;
            }
            if let Some(handle) = recent.take_saved(&path) {
                self.thumbnails.insert(path, Ok(handle));
                continue;
            }
            if !self.pending.insert(path.clone()) {
                continue;
            }
            let wanted = self.wanted.clone();
            jobs.push(Task::perform(
                async move {
                    let input = path.clone();
                    let permit = DECODERS
                        .clone()
                        .acquire_owned()
                        .await
                        .expect("decoder semaphore");
                    let result = tokio::task::spawn_blocking(move || {
                        let _permit = permit;
                        if !wanted.lock().expect("wanted previews").contains(&input) {
                            return None;
                        }
                        Some((|| {
                            let bytes = media::read(&input).map_err(|e| format!("{e:#}"))?;
                            let (image, _) =
                                media::decode_image(&bytes).map_err(|e| format!("{e:#}"))?;
                            Ok(handle(image.into_rgba8()))
                        })())
                    })
                    .await
                    .unwrap_or_else(|e| Some(Err(e.to_string())));
                    (path, result)
                },
                |(p, r)| Message::Thumbnail(p, r),
            ));
        }
        if jobs.is_empty() {
            Task::none()
        } else {
            Task::batch(jobs)
        }
    }
    pub fn thumbnail(&self, media: &Media) -> Element<'_, crate::ui::Message> {
        match media
            .thumbnail
            .as_ref()
            .and_then(|p| self.thumbnails.get(p))
        {
            Some(Ok(handle)) => crate::image_transition::preview(
                theme::button(
                    container(image(handle.clone()).content_fit(iced::ContentFit::Contain))
                        .max_width(THUMBNAIL_MAX_WIDTH)
                        .max_height(THUMBNAIL_MAX_HEIGHT),
                )
                .on_press(crate::ui::Message::OpenImage(
                    ImageTarget::Saved(media.clone()),
                    None,
                ))
                .style(theme::text_button),
                handle.clone(),
            ),
            Some(Err(error)) => text(format!("Preview unavailable: {error}"))
                .size(12)
                .into(),
            None => text("Loading image preview…").size(12).into(),
        }
    }
    pub fn chat_attachment(
        &self,
        attachment: &ChatAttachment,
        muted: iced::Color,
        audio: &crate::ui::audio::Player,
    ) -> Element<'_, crate::ui::Message> {
        match attachment {
            ChatAttachment::Image(image) => self.thumbnail(image),
            ChatAttachment::File(file) => {
                let file_button = theme::button(file_row(
                    &file.name,
                    file.mime.as_deref(),
                    file.recording.as_ref(),
                    format!("{} · {} bytes", file.name, file.bytes),
                    muted,
                ))
                .padding(0)
                .style(theme::text_button)
                .on_press(crate::ui::Message::PreviewAttachment(
                    file.snapshot.clone(),
                    file.name.clone().into(),
                ));
                if crate::ui::audio::supported(Path::new(&file.name)) {
                    column![file_button, audio.controls(&file.snapshot)]
                        .spacing(4)
                        .into()
                } else {
                    file_button.into()
                }
            }
        }
    }

    pub fn attachment(
        &self,
        attachment: &ChatAttachment,
        remove: crate::ui::Message,
    ) -> Element<'_, crate::ui::Message> {
        let base: Element<'_, crate::ui::Message> = match attachment {
            ChatAttachment::File(file) => {
                let playable = crate::ui::audio::supported(Path::new(&file.name));
                let icon = if playable {
                    Icon::Play
                } else {
                    file_icon(&file.name, file.mime.as_deref())
                };
                let label =
                    crate::ellipsized_text::shrinking_ellipsized_text(&file.name, 11., None);
                let label = iced::widget::tooltip(
                    label,
                    text(recording_caption(
                        match &file.mime {
                            Some(mime) => format!("{} · {mime}", file.name),
                            None => file.name.clone(),
                        },
                        file.recording.as_ref(),
                    ))
                    .size(12),
                    iced::widget::tooltip::Position::Top,
                )
                .style(theme::footer_surface);
                let tile = container(
                    column![icon.view(24.), label]
                        .spacing(4)
                        .align_x(iced::Center),
                )
                .padding([4, 5])
                .center(ATTACHMENT_SIDE);
                if playable {
                    theme::button(tile)
                        .padding(0)
                        .style(theme::attachment_button)
                        .on_press(crate::ui::Message::PreviewAttachment(
                            file.snapshot.clone(),
                            file.name.clone().into(),
                        ))
                        .into()
                } else {
                    tile.style(theme::card).into()
                }
            }
            ChatAttachment::Image(media) => {
                let thumbnail = media
                    .thumbnail
                    .as_ref()
                    .and_then(|p| self.thumbnails.get(p));
                let preview: Element<'_, crate::ui::Message> = match thumbnail {
                    Some(Ok(handle)) => image(handle.clone())
                        .width(56)
                        .height(56)
                        .content_fit(iced::ContentFit::Contain)
                        .into(),
                    Some(Err(_)) => text("Preview unavailable").size(10).into(),
                    None => text("Loading…").size(10).into(),
                };
                let base = theme::button(container(preview).center_x(56).center_y(56))
                    .padding(8)
                    .width(ATTACHMENT_SIDE)
                    .height(ATTACHMENT_SIDE)
                    .style(theme::attachment_button)
                    .on_press(crate::ui::Message::OpenImage(
                        ImageTarget::Saved(media.clone()),
                        None,
                    ));
                match thumbnail {
                    Some(Ok(handle)) => crate::image_transition::preview(base, handle.clone()),
                    _ => base.into(),
                }
            }
        };
        let remove = container(icon_tip(
            theme::button(container(Icon::X.view(14.)).center_y(20))
                .padding([0, 5])
                .style(theme::attachment_remove)
                .on_press(remove),
            "Remove attachment",
        ))
        .width(ATTACHMENT_SIDE)
        .height(ATTACHMENT_SIDE)
        .align_x(iced::Right)
        .padding(3);
        hover(base, remove)
    }
    pub fn open(&mut self, path: PathBuf) -> Task<Message> {
        self.open_source(move |cancel| raster(Arc::new(media::read(&path)?), cancel))
    }
    pub fn open_bytes(&mut self, bytes: Arc<Vec<u8>>) -> Task<Message> {
        self.open_source(move |cancel| {
            if !crate::svg::looks_like_xml(&bytes) {
                return raster(bytes, cancel);
            }
            let tree = crate::svg::parse(&bytes)?;
            let image = crate::svg::render(&tree, crate::svg::VIEWER_BOUNDS, 1.)?;
            Ok(gif::Frames::still(handle(image)))
        })
    }
    fn open_source(
        &mut self,
        decode: impl FnOnce(&AtomicBool) -> anyhow::Result<gif::Frames> + Send + 'static,
    ) -> Task<Message> {
        self.close();
        self.generation = self.generation.wrapping_add(1);
        self.cancel = Arc::new(AtomicBool::new(false));
        let cancel = self.cancel.clone();
        let open = Task::future(async move {
            let permit = DECODERS.clone().acquire_owned().await.expect("decoder semaphore");
            tokio::task::spawn_blocking(move || {
                let _permit = permit;
                if cancel.load(Ordering::Relaxed) {
                    return Err("Image decoding cancelled".into());
                }
                decode(&cancel).map(Arc::new).map_err(|e| format!("{e:#}"))
            })
            .await
            .map_err(|e| e.to_string())?
        })
        .and_then(|frames| gif::Ready::first(frames).map_err(|error| {
            format!("Could not prepare image for display: {error}. Close and reopen the image to retry.")
        }));
        self.play(open)
    }

    fn play(&mut self, frame: Task<Result<gif::Ready, String>>) -> Task<Message> {
        let (task, abort) = frame.abortable();
        self.playback = Some(abort.abort_on_drop());
        self.error = None;
        let generation = self.generation;
        task.map(move |result| Message::Frame(generation, result))
    }
    pub fn animate_from(
        &mut self,
        source: crate::image_transition::Source,
        natural: Size,
        gif: bool,
    ) {
        source.hide(true);
        self.transition = Some(Transition {
            source,
            natural,
            controls: if gif { 1. } else { 0. },
            controls_motion: None,
            return_to_source: true,
            close_from: 1.,
            amount: 0.,
            motion: Some(Motion {
                started: Instant::now(),
                from: 0.,
                to: 1.,
            }),
            closing: false,
        });
    }
    pub fn request_close(&mut self, now: Instant) -> bool {
        let Some(transition) = &mut self.transition else {
            return false;
        };
        if !transition.closing {
            transition.closing = true;
            transition.close_from = transition.amount;
            transition.controls_motion = None;
            transition.motion = (transition.amount > 0.).then_some(Motion {
                started: now,
                from: transition.amount,
                to: 0.,
            });
            self.playback = None;
            self.cancel.store(true, Ordering::Relaxed);
        }
        transition.motion.is_some()
    }
    pub fn invalidate_return(&mut self) {
        if let Some(transition) = &mut self.transition
            && transition.return_to_source
        {
            if transition.closing {
                transition.close_from = transition.amount;
            }
            transition.return_to_source = false;
        }
    }
    pub fn finished_closing(&self) -> bool {
        self.transition
            .as_ref()
            .is_some_and(|t| t.closing && t.motion.is_none())
    }
    pub fn backdrop_opacity(&self) -> f32 {
        self.transition.as_ref().map_or(1., |t| t.amount)
    }
    pub fn close(&mut self) {
        self.transition = None;
        self.cancel.store(true, Ordering::Relaxed);
        self.picture = None;
        self.playback = None;
        self.error = None;
    }
    pub fn update(&mut self, message: Message) -> Task<Message> {
        match message {
            Message::Tick(now) => {
                if let Some(transition) = &mut self.transition {
                    transition.advance(now);
                }
            }
            Message::Thumbnail(path, result) => {
                self.pending.remove(&path);
                if let Some(result) = result
                    && self.wanted.lock().expect("wanted previews").contains(&path)
                {
                    self.thumbnails.insert(path, result);
                }
            }
            Message::Frame(generation, result)
                if self.generation == generation && !self.cancel.load(Ordering::Relaxed) =>
            {
                let frame = match result {
                    Ok(frame) => frame,
                    Err(error) => {
                        self.playback = None;
                        self.error = Some(if self.picture.is_some() {
                            format!("GIF playback stopped: {error}. Press Play to retry.")
                        } else {
                            self.transition = None;
                            format!("Could not open image: {error}")
                        });
                        return Task::none();
                    }
                };
                if self.picture.is_none()
                    && let Some(transition) = &mut self.transition
                {
                    let controls = if frame.animated() { 1. } else { 0. };
                    if transition.controls != controls {
                        transition.controls_motion = Some(Motion {
                            started: Instant::now(),
                            from: transition.controls,
                            to: controls,
                        });
                    }
                }
                if frame.animated() {
                    let (ready, next) = frame.present(self.picture.as_ref().map(|p| &p.allocation));
                    if let Some(ready) = ready {
                        self.picture = Some(ready);
                    }
                    return self.play(next);
                }
                self.playback = None;
                self.picture = Some(frame);
            }
            Message::Toggle if !self.cancel.load(Ordering::Relaxed) => {
                if let Some(frame) = &self.picture
                    && frame.animated()
                {
                    if self.playback.take().is_some() {
                        self.generation = self.generation.wrapping_add(1);
                    } else {
                        return self.play(frame.resume());
                    }
                }
            }
            _ => {}
        }
        Task::none()
    }
    pub fn subscription(&self) -> Subscription<Message> {
        if self.transition.as_ref().is_some_and(Transition::animating) {
            iced::time::every(Duration::from_millis(16)).map(Message::Tick)
        } else {
            Subscription::none()
        }
    }
    pub fn view(
        &self,
        title: String,
        description: String,
        width: f32,
        height: f32,
    ) -> Element<'_, crate::ui::Message> {
        if let Some(transition) = &self.transition
            && (transition.animating() || self.picture.is_none() || transition.closing)
        {
            let handle = match &self.picture {
                Some(picture) => picture.allocation.handle().clone(),
                _ => transition.source.handle.clone(),
            };
            let window = Size::new(width, height);
            let destination = modal_bounds(
                transition.natural,
                window,
                transition.controls * GIF_CONTROLS_HEIGHT,
            );
            let fade = transition.closing && !transition.return_to_source;
            let position = if fade {
                transition.close_from
            } else {
                transition.amount
            };
            let bounds = crate::image_transition::interpolate(
                transition.source.bounds,
                destination,
                position,
            );
            let clip = crate::image_transition::interpolate(
                transition.source.clip,
                Rectangle::with_size(window),
                position,
            );
            return mouse_area(Element::new(crate::image_transition::Flight {
                handle,
                bounds,
                clip,
                opacity: if fade {
                    if transition.close_from > 0. {
                        (transition.amount / transition.close_from).clamp(0., 1.)
                    } else {
                        0.
                    }
                } else {
                    1.
                },
            }))
            .on_press(crate::ui::Message::Dismiss)
            .into();
        }
        let available_width = (width - 2. * MODAL_MARGIN).max(1.);
        let available_height = (height - 2. * MODAL_MARGIN).max(1.);
        let body: Element<'_, crate::ui::Message> = match &self.picture {
            None => text(self.error.as_deref().unwrap_or("Loading image…")).into(),
            Some(loaded) => {
                let animated = loaded.animated();
                let picture = container(image(loaded.allocation.handle().clone()))
                    .max_width(available_width)
                    .max_height(
                        (available_height - if animated { GIF_CONTROLS_HEIGHT } else { 0. })
                            .max(1.),
                    );
                let info = container(
                    column![
                        crate::ellipsized_text::shrinking_ellipsized_text(
                            &title,
                            INFO_TITLE_SIZE,
                            Some(theme::IMAGE_TEXT)
                        ),
                        text(description).size(INFO_DETAIL_SIZE),
                    ]
                    .spacing(INFO_LINE_SPACING),
                )
                .max_width(600)
                .padding(INFO_PADDING)
                .style(|_| container::Style {
                    background: Some(theme::SCRIM.into()),
                    text_color: Some(theme::IMAGE_TEXT),
                    ..Default::default()
                });
                let mut body = column![hover(picture, info)]
                    .spacing(8)
                    .align_x(iced::Center);
                if animated {
                    let (icon, label) = if self.playback.is_some() {
                        (Icon::Pause, "Pause")
                    } else {
                        (Icon::Play, "Play")
                    };
                    body = body.push(icon_tip(
                        theme::button(container(icon.view(16.)).center(20))
                            .padding(6)
                            .on_press(crate::ui::Message::Image(Message::Toggle)),
                        label,
                    ));
                }
                if let Some(error) = &self.error {
                    body = body.push(text(error).size(12));
                }
                body.into()
            }
        };
        mouse_area(body)
            .on_press(crate::ui::Message::Dismiss)
            .into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_renderer::upload;
    use iced::{
        advanced::{layout, widget::Tree},
        mouse,
    };

    fn preview_source() -> crate::image_transition::Source {
        let preview = image::Handle::from_rgba(48, 32, vec![255; 48 * 32 * 4]);
        let message = crate::image_transition::tests::activate(
            crate::image_transition::preview(
                theme::button(image(preview.clone())).padding(0).on_press(
                    crate::ui::Message::OpenImage(ImageTarget::Markdown("image.png".into()), None),
                ),
                preview,
            ),
            iced::Point::new(30., 20.),
        );
        let crate::ui::Message::OpenImage(_, Some(source)) = message else {
            panic!("image activation")
        };
        source
    }

    #[tokio::test]
    async fn zoom_waits_for_gpu_ready_and_closing_releases_the_image() {
        use iced::{
            advanced::image::Renderer as _,
            futures::{FutureExt, StreamExt},
        };
        let bytes = Arc::new(include_bytes!("fixtures/media.png").to_vec());
        let dimensions = radar_core::media::image_dimensions(&bytes).unwrap();
        let natural = Size::new(dimensions.0 as f32, dimensions.1 as f32);
        let mut viewer = Viewer::default();
        let task = viewer.open_bytes(bytes);
        viewer.animate_from(preview_source(), natural, false);
        let mut stream = iced_runtime::task::into_stream(task).unwrap();
        let Some(iced_runtime::Action::Image(iced_runtime::image::Action::Allocate(
            handle,
            sender,
        ))) = stream.next().await
        else {
            panic!("decoded images must request a GPU allocation before presentation")
        };
        let _ = viewer.update(Message::Tick(Instant::now() + ZOOM_DURATION));
        assert!(stream.next().now_or_never().is_none());
        let renderer = crate::test_renderer::new(16.);
        let footprint = |viewer: &Viewer| {
            let window = Size::new(800., 600.);
            let mut view = viewer.view(String::new(), String::new(), window.width, window.height);
            let mut tree = Tree::new(view.as_widget());
            view.as_widget_mut()
                .layout(
                    &mut tree,
                    &renderer,
                    &layout::Limits::new(Size::ZERO, window),
                )
                .bounds()
        };
        assert!(footprint(&viewer).contains(iced::Point::new(750., 550.)));
        let allocation = renderer.load_image(&handle).unwrap();
        let pin = allocation.downgrade();
        sender.send(Ok(allocation)).unwrap();
        let Some(iced_runtime::Action::Output(message)) = stream.next().await else {
            panic!("expected GPU-ready completion");
        };
        let _ = viewer.update(message);
        assert!(stream.next().await.is_none());
        assert_eq!(
            viewer.picture.as_ref().unwrap().allocation.handle().id(),
            handle.id()
        );
        let settled = footprint(&viewer);
        assert!(settled.contains(iced::Point::new(natural.width * 0.9, natural.height * 0.9)));
        assert!(!settled.contains(iced::Point::new(natural.width * 1.1, natural.height * 1.1)));
        assert!(pin.upgrade().is_some());
        viewer.close();
        assert!(
            pin.upgrade().is_none(),
            "closing must release the GPU allocation"
        );
    }

    #[tokio::test]
    async fn closing_aborts_the_initial_upload_and_upload_failure_is_actionable() {
        use iced::{advanced::image::Renderer as _, futures::StreamExt};
        for close_before_ready in [false, true] {
            let mut viewer = Viewer::default();
            let task = viewer.open_bytes(Arc::new(include_bytes!("fixtures/media.png").to_vec()));
            viewer.animate_from(preview_source(), Size::new(48., 32.), false);
            assert!(
                !iced_runtime::futures::subscription::into_recipes(viewer.subscription())
                    .is_empty()
            );
            let mut stream = iced_runtime::task::into_stream(task).unwrap();
            let Some(iced_runtime::Action::Image(iced_runtime::image::Action::Allocate(
                handle,
                sender,
            ))) = stream.next().await
            else {
                panic!("allocation request")
            };
            let renderer = crate::test_renderer::new(16.);
            if close_before_ready {
                viewer.close();
                sender.send(renderer.load_image(&handle)).unwrap();
                assert!(stream.next().await.is_none());
                assert!(viewer.picture.is_none());
                assert!(viewer.error.is_none());
            } else {
                sender
                    .send(Err(iced_runtime::image::Error::OutOfMemory))
                    .unwrap();
                let Some(iced_runtime::Action::Output(message)) = stream.next().await else {
                    panic!("allocation completion")
                };
                let _ = viewer.update(message);
                let error = viewer.error.as_ref().unwrap();
                assert!(!error.is_empty());
            }
            assert!(
                iced_runtime::futures::subscription::into_recipes(viewer.subscription()).is_empty()
            );
        }
    }

    #[test]
    fn attachment_remove_is_hover_only_and_does_not_open_modal() {
        use iced::Point;
        let dir = tempfile::tempdir().unwrap();
        let media = radar_core::media::MediaStore::new(dir.path().into())
            .image(include_bytes!("fixtures/media.png"))
            .unwrap();
        let mut viewer = Viewer::default();
        viewer.thumbnails.insert(
            media.thumbnail.clone().unwrap(),
            Ok(image::Handle::from_rgba(48, 16, vec![255; 48 * 16 * 4])),
        );
        let mut renderer = crate::test_renderer::new(16.);
        let media = ChatAttachment::Image(media);
        let mut view = viewer.attachment(&media, crate::ui::Message::RemoveAttachment(3, 17));
        let mut tree = Tree::new(view.as_widget());
        let size = view
            .as_widget_mut()
            .layout(
                &mut tree,
                &renderer,
                &layout::Limits::new(Size::ZERO, Size::new(400., 400.)),
            )
            .size();
        let mut ui = iced_runtime::UserInterface::build(
            crate::pointer_input::pointer_input(view, false, Default::default()),
            size,
            iced_runtime::user_interface::Cache::new(),
            &mut renderer,
        );
        let corner = Rectangle::new(
            Point::new(size.width * 2. / 3., 0.),
            Size::new(size.width / 3., size.height / 3.),
        );
        let remove = corner.center();
        let base = Point::new(size.width / 4., size.height * 0.75);
        for (point, remove) in [(remove, true), (base, false)] {
            let mut messages = vec![];
            ui.update(
                &[
                    iced::Event::Mouse(mouse::Event::CursorMoved { position: point }),
                    iced::Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)),
                    iced::Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)),
                ],
                mouse::Cursor::Available(point),
                &mut renderer,
                &mut iced::advanced::clipboard::Null,
                &mut messages,
            );
            if remove {
                assert!(matches!(
                    messages.as_slice(),
                    [crate::ui::Message::RemoveAttachment(3, 17)]
                ));
            } else {
                let [crate::ui::Message::OpenImage(ImageTarget::Saved(opened), Some(source))] =
                    messages.as_slice()
                else {
                    panic!("{messages:?}")
                };
                assert_eq!(Some(opened), media.image());
                assert!((source.bounds.width / source.bounds.height - 3.).abs() < 0.001);
                assert_eq!(
                    source.bounds.center(),
                    Point::new(size.width / 2., size.height / 2.)
                );
            }
        }
    }

    #[tokio::test]
    async fn modal_keeps_natural_size_and_fits_both_window_axes() {
        let renderer = crate::test_renderer::new(16.);
        for (width, height, animated) in [
            (96, 64, false),
            (96, 64, true),
            (1600, 400, false),
            (400, 1600, false),
            (400, 1600, true),
        ] {
            let count = if animated { 2 } else { 1 };
            let frames = gif::Frames::cached(
                vec![Duration::from_millis(100); count],
                (0..count)
                    .map(|_| {
                        image::Handle::from_rgba(
                            width,
                            height,
                            vec![255; (width * height * 4) as usize],
                        )
                    })
                    .collect(),
            );
            let viewer = Viewer {
                picture: Some(
                    upload(&renderer, gif::Ready::first(Arc::new(frames)))
                        .await
                        .unwrap(),
                ),
                ..Default::default()
            };
            let mut view = viewer.view(
                "/long/path/to/image.png".into(),
                "resolution · bytes".into(),
                800.,
                600.,
            );
            let mut tree = Tree::new(view.as_widget());
            let node = view.as_widget_mut().layout(
                &mut tree,
                &renderer,
                &layout::Limits::new(Size::ZERO, Size::new(800., 600.)),
            );
            let picture = node.children()[0].size();
            let controls_height = node.size().height - picture.height;
            assert_eq!(controls_height > 0., animated);
            assert!(picture.width > 0. && picture.height > 0.);
            assert!(picture.width <= width as f32 && picture.height <= height as f32);
            assert!(node.size().width <= 800. && node.size().height <= 600.);
            let destination = modal_bounds(
                Size::new(width as f32, height as f32),
                Size::new(800., 600.),
                if animated { GIF_CONTROLS_HEIGHT } else { 0. },
            );
            assert_eq!(destination.size(), picture);
            assert_eq!(destination.x, (800. - node.size().width) / 2.);
            assert_eq!(
                destination.y,
                (600. - node.size().height) / 2.,
                "animation must land exactly on the settled image, including GIF controls"
            );
        }
    }

    #[tokio::test]
    async fn metadata_is_hover_only_and_playback_click_does_not_dismiss() {
        use iced::Point;
        let mut renderer = crate::test_renderer::new(16.);
        let mut viewer = Viewer::default();
        let load = viewer.open_bytes(Arc::new(include_bytes!("fixtures/media.gif").to_vec()));
        let _next = viewer.update(upload(&renderer, load).await);
        let mut view = viewer.view("image.gif".into(), "96 × 64 · 123 bytes".into(), 800., 600.);
        let mut tree = Tree::new(view.as_widget());
        let node = view.as_widget_mut().layout(
            &mut tree,
            &renderer,
            &layout::Limits::new(Size::ZERO, Size::new(800., 600.)),
        );
        let picture = node.children()[0].bounds();
        let playback = node.children()[1].bounds();
        let mut ui = iced_runtime::UserInterface::build(
            view,
            Size::new(800., 600.),
            iced_runtime::user_interface::Cache::new(),
            &mut renderer,
        );
        for (point, toggle) in [
            (playback.center(), true),
            (Point::new(4., 4.), false),
            (
                iced::Point::new(picture.center_x(), picture.y + picture.height - 1.),
                false,
            ),
        ] {
            let mut messages = Vec::new();
            ui.update(
                &[
                    iced::Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)),
                    iced::Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)),
                ],
                mouse::Cursor::Available(point),
                &mut renderer,
                &mut iced::advanced::clipboard::Null,
                &mut messages,
            );
            if toggle {
                assert!(matches!(
                    messages.as_slice(),
                    [crate::ui::Message::Image(Message::Toggle)]
                ));
            } else {
                assert!(matches!(messages.as_slice(), [crate::ui::Message::Dismiss]));
            }
        }
    }

    #[tokio::test]
    async fn stale_decodes_do_not_restore_closed_images_or_invisible_thumbnails() {
        let dir = tempfile::tempdir().unwrap();
        let media = radar_core::media::MediaStore::new(dir.path().into())
            .image(include_bytes!("fixtures/media.gif"))
            .unwrap();
        let renderer = crate::test_renderer::new(16.);
        let mut viewer = Viewer::default();
        let mut recent = RecentPreviews::default();
        let stale = upload(&renderer, viewer.open(media.path.clone())).await;
        viewer.close();
        let _ = viewer.update(stale.clone());
        assert!(viewer.picture.is_none());
        let load = viewer.open(media.path.clone());
        let _ = viewer.update(stale);
        assert!(viewer.picture.is_none());
        let _next = viewer.update(upload(&renderer, load).await);
        let handle = viewer.picture.as_ref().unwrap().allocation.handle().clone();
        let _task = viewer.prepare(&mut recent, std::slice::from_ref(&media));
        let _task = viewer.prepare(&mut recent, &[]);
        let _ = viewer.update(Message::Thumbnail(
            media.thumbnail.clone().unwrap(),
            Some(Ok(handle.clone())),
        ));
        assert!(viewer.thumbnails.is_empty());
        let _task = viewer.prepare(&mut recent, std::slice::from_ref(&media));
        let _task = viewer.prepare(&mut recent, &[]);
        let _task = viewer.prepare(&mut recent, std::slice::from_ref(&media));
        let thumbnail = media.thumbnail.clone().unwrap();
        let _ = viewer.update(Message::Thumbnail(thumbnail.clone(), None));
        assert!(!viewer.thumbnails.contains_key(&thumbnail));
        assert!(!viewer.pending.contains(&thumbnail));
        let _retry = viewer.prepare(&mut recent, std::slice::from_ref(&media));
        assert!(viewer.pending.contains(&thumbnail));
        let _ = viewer.update(Message::Thumbnail(
            thumbnail.clone(),
            Some(Ok(handle.clone())),
        ));
        let _ = viewer.prepare(&mut recent, &[]);
        let hit = viewer.prepare(&mut recent, &[media]);
        assert!(iced_runtime::task::into_stream(hit).is_none());
        assert_eq!(
            viewer.thumbnails[&thumbnail].as_ref().unwrap().id(),
            handle.id()
        );
    }
    #[tokio::test(start_paused = true)]
    async fn playback_preserves_lateness_and_rejects_frames_queued_before_pause() {
        use tokio::time::{Instant, advance};
        let renderer = crate::test_renderer::new(16.);
        let mut viewer = Viewer::default();
        let load = viewer.open_bytes(Arc::new(include_bytes!("fixtures/media.gif").to_vec()));
        let next = viewer.update(upload(&renderer, load).await);
        let displayed = |viewer: &Viewer| viewer.picture.as_ref().unwrap().allocation.handle().id();
        let first = displayed(&viewer);
        assert!(
            iced_runtime::futures::subscription::into_recipes(viewer.subscription()).is_empty()
        );

        let second = upload(&renderer, next).await;
        advance(Duration::from_millis(150)).await;
        let next = viewer.update(second);
        let other = displayed(&viewer);
        assert_ne!(first, other);
        let start = Instant::now();
        let queued = upload(&renderer, next).await;
        assert!(start.elapsed().abs_diff(Duration::from_millis(80)) <= Duration::from_millis(1));

        let _ = viewer.update(Message::Toggle);
        advance(Duration::from_secs(3)).await;
        let resumed = viewer.update(Message::Toggle);
        let _ = viewer.update(queued);
        assert_eq!(displayed(&viewer), other);
        let start = Instant::now();
        let next = viewer.update(upload(&renderer, resumed).await);
        assert!(start.elapsed().abs_diff(Duration::from_millis(230)) <= Duration::from_millis(1));
        assert_eq!(displayed(&viewer), first);

        let second = upload(&renderer, next).await;
        advance(Duration::from_millis(625)).await;
        let next = viewer.update(second);
        let start = Instant::now();
        let next = viewer.update(upload(&renderer, next).await);
        assert!(start.elapsed().abs_diff(Duration::from_millis(205)) <= Duration::from_millis(1));
        assert_eq!(displayed(&viewer), first);

        let expired = upload(&renderer, next).await;
        advance(Duration::from_millis(240)).await;
        let next = viewer.update(expired);
        assert_eq!(displayed(&viewer), first);
        let start = Instant::now();
        let _next = viewer.update(upload(&renderer, next).await);
        assert!(start.elapsed().abs_diff(Duration::from_millis(60)) <= Duration::from_millis(1));
        assert_eq!(displayed(&viewer), other);
    }
}
