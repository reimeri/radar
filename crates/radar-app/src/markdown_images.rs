use crate::{recent_previews::RecentPreviews, theme};
use iced::{
    Element, Length, Size, Task,
    widget::{container, image, responsive, space, text, tooltip},
};
use std::{
    collections::{HashMap, VecDeque},
    path::Path,
    sync::{Arc, LazyLock},
};

const MAX_PREVIEW_WIDTH: f32 = 640.;
const MAX_PREVIEW_HEIGHT: f32 = 440.;

static LOADERS: LazyLock<Arc<tokio::sync::Semaphore>> =
    LazyLock::new(|| Arc::new(tokio::sync::Semaphore::new(2)));

const MAX_QUEUED_DECODE_KIB: usize = 64 * 1024;
static DECODE_QUEUE_KIB: LazyLock<Arc<tokio::sync::Semaphore>> =
    LazyLock::new(|| Arc::new(tokio::sync::Semaphore::new(MAX_QUEUED_DECODE_KIB)));

pub type LinkPosition = (usize, (usize, usize));

#[derive(Debug)]
pub struct Loaded {
    pub url: String,
    link: LinkPosition,
    pub bytes: Arc<Vec<u8>>,
    pub width: u32,
    pub height: u32,
    preview: image::Handle,
    preview_bytes: usize,
}
impl Loaded {
    pub(crate) fn retained_bytes(&self) -> usize {
        self.bytes.capacity() + self.preview_bytes
    }
}
#[derive(Clone, Debug)]
pub enum Message {
    Dimensions {
        url: String,
        generation: u64,
        dimensions: (u32, u32),
    },
    Loaded {
        url: String,
        generation: u64,
        result: Result<Arc<Loaded>, String>,
    },
}
struct Slot {
    link: LinkPosition,
    generation: u64,
    source: Option<radar_core::markdown_image::Source>,
    dimensions: Option<(u32, u32)>,
    result: Option<Result<Arc<Loaded>, String>>,
    _task: Option<iced::task::Handle>,
}
#[derive(Default)]
pub struct Cache {
    session: Option<String>,
    generation: u64,
    slots: HashMap<String, Slot>,
    pub audio: HashMap<String, std::path::PathBuf>,
    dimensions: VecDeque<(radar_core::markdown_image::Source, (u32, u32))>,
}
impl Cache {
    pub fn prepare(
        &mut self,
        recent: &mut RecentPreviews,
        session: Option<(&str, &Path)>,
        urls: HashMap<String, LinkPosition>,
    ) -> Task<Message> {
        let id = session.map(|(id, _)| id);
        if self.session.as_deref() != id {
            recent.clear_markdown();
            self.slots.clear();
            self.audio.clear();
            self.session = id.map(str::to_owned);
        }
        self.audio.retain(|url, _| urls.contains_key(url));
        for (_, slot) in self.slots.extract_if(|url, _| !urls.contains_key(url)) {
            if let Some(Ok(image)) = slot.result {
                recent.store_markdown(image);
            }
        }
        let Some((_, workspace)) = session else {
            return Task::none();
        };
        let mut tasks = Vec::new();
        for (url, link) in urls {
            if self.audio.contains_key(&url)
                || self.slots.get(&url).is_some_and(|slot| slot.link >= link)
            {
                continue;
            }
            self.generation = self.generation.wrapping_add(1);
            let generation = self.generation;
            if let Some(image) = recent.take_markdown(&url)
                && image.link >= link
            {
                let link = image.link;
                let dimensions = Some((image.width, image.height));
                let result = self.admit(Ok(image));
                self.slots.insert(
                    url,
                    Slot {
                        link,
                        generation,
                        source: None,
                        dimensions,
                        result: Some(result),
                        _task: None,
                    },
                );
                continue;
            }
            let source = radar_core::markdown_image::Source::resolve(workspace, &url)
                .map_err(|e| format!("{e:#}"));
            if let Ok(radar_core::markdown_image::Source::File(path)) = &source
                && crate::ui::audio::supported(path)
            {
                self.audio.insert(url, path.clone());
                continue;
            }
            let dimensions = source.as_ref().ok().and_then(|key| {
                let index = self
                    .dimensions
                    .iter()
                    .position(|(source, _)| source == key)?;
                let entry = self.dimensions.remove(index).expect("cached dimensions");
                let dimensions = entry.1;
                self.dimensions.push_back(entry);
                Some(dimensions)
            });
            let key = source.as_ref().ok().cloned();
            let destination = url.clone();
            let (sender, receiver) = iced::futures::channel::mpsc::unbounded();
            let notify_url = url.clone();
            let loading = Task::perform(
                async move {
                    let result = load(destination.clone(), link, source, move |dimensions| {
                        let _ = sender.unbounded_send(Message::Dimensions {
                            url: notify_url.clone(),
                            generation,
                            dimensions,
                        });
                    })
                    .await;
                    Message::Loaded {
                        url: destination,
                        generation,
                        result,
                    }
                },
                |message| message,
            );
            let (task, handle) =
                Task::batch([Task::run(receiver, |message| message), loading]).abortable();
            self.slots.insert(
                url,
                Slot {
                    link,
                    generation,
                    source: key,
                    dimensions,
                    result: None,
                    _task: Some(handle.abort_on_drop()),
                },
            );
            tasks.push(task);
        }
        if tasks.is_empty() {
            Task::none()
        } else {
            Task::batch(tasks)
        }
    }
    pub fn update(&mut self, message: Message) {
        let (url, generation) = match &message {
            Message::Dimensions {
                url, generation, ..
            }
            | Message::Loaded {
                url, generation, ..
            } => (url, *generation),
        };
        if !self
            .slots
            .get(url)
            .is_some_and(|slot| slot.generation == generation)
        {
            return;
        }
        let dimensions = match &message {
            Message::Dimensions { dimensions, .. } => Some(*dimensions),
            Message::Loaded { result, .. } => result
                .as_ref()
                .ok()
                .map(|loaded| (loaded.width, loaded.height)),
        };
        if let Some(dimensions) = dimensions {
            let slot = self.slots.get_mut(url).expect("current slot");
            slot.dimensions = Some(dimensions);
            if let Some(source) = &slot.source {
                self.dimensions.retain(|(key, _)| key != source);
                self.dimensions.push_back((source.clone(), dimensions));
                if self.dimensions.len() > 256 {
                    self.dimensions.pop_front();
                }
            }
        }
        if let Message::Loaded { url, result, .. } = message {
            let result = self.admit(result);
            self.slots.get_mut(&url).expect("current slot").result = Some(result);
        }
    }
    fn admit(&self, result: Result<Arc<Loaded>, String>) -> Result<Arc<Loaded>, String> {
        let image = result?;
        let retained: usize = self
            .slots
            .values()
            .filter_map(|slot| slot.result.as_ref()?.as_ref().ok())
            .map(|loaded| loaded.retained_bytes())
            .sum();
        if retained + image.retained_bytes() > radar_core::media::MAX_ANIMATION_BYTES {
            Err("Visible Markdown images exceed the 256 MiB cache limit. Use fewer/smaller images, or scroll other image messages out of view and retry.".into())
        } else {
            Ok(image)
        }
    }
    pub fn loaded(&self, url: &str) -> Option<Arc<Loaded>> {
        self.slots.get(url)?.result.as_ref()?.as_ref().ok().cloned()
    }
    pub fn retry(&mut self, url: &str) {
        self.slots.remove(url);
    }
    pub fn view(&self, url: &str) -> Element<'static, crate::ui::Message> {
        let slot = self.slots.get(url);
        let dimensions = slot.and_then(|s| s.dimensions).unwrap_or((640, 440));
        let result = slot.and_then(|s| s.result.clone());
        let url = url.to_owned();
        responsive(move |available| {
            let (width, height) = (dimensions.0 as f32, dimensions.1 as f32);
            let scale = (available.width.min(MAX_PREVIEW_WIDTH) / width)
                .min(MAX_PREVIEW_HEIGHT / height)
                .min(1.);
            let size = Size::new(width * scale, height * scale);
            let content: Element<'_, crate::ui::Message> = match &result {
                Some(Ok(loaded)) => crate::image_transition::preview(
                    theme::button(
                        image(loaded.preview.clone())
                            .width(size.width)
                            .height(size.height)
                            .content_fit(iced::ContentFit::Contain),
                    )
                    .padding(0)
                    .on_press(crate::ui::Message::OpenImage(
                        crate::ui::ImageTarget::Markdown(url.clone()),
                        None,
                    ))
                    .style(theme::text_button),
                    loaded.preview.clone(),
                ),
                Some(Err(error)) => tooltip(
                    theme::button(
                        text("Image unavailable · Retry image")
                            .size(14)
                            .width(Length::Fill)
                            .height(Length::Fill)
                            .center(),
                    )
                    .padding(0)
                    .width(size.width)
                    .height(size.height)
                    .on_press(crate::ui::Message::RetryMarkdownImage(url.clone()))
                    .style(theme::secondary),
                    container(
                        text(format!(
                            "Image unavailable: {error}\nClick the rectangle to retry."
                        ))
                        .size(12),
                    )
                    .max_width(360)
                    .padding(8),
                    tooltip::Position::FollowCursor,
                )
                .style(theme::footer_surface)
                .into(),
                None => container(space())
                    .width(size.width)
                    .height(size.height)
                    .style(theme::card)
                    .into(),
            };
            content
        })
        .height(Length::Shrink)
        .into()
    }
}

async fn load(
    url: String,
    link: LinkPosition,
    source: Result<radar_core::markdown_image::Source, String>,
    dimensions: impl Fn((u32, u32)) + Clone + Send + Sync + 'static,
) -> Result<Arc<Loaded>, String> {
    let source = source?;
    let loading = LOADERS
        .clone()
        .acquire_owned()
        .await
        .expect("image loader semaphore");
    let bytes = source
        .read_with_dimensions(dimensions.clone())
        .await
        .map_err(|e| format!("{e:#}"))?;
    let queued_kib = bytes.len().div_ceil(1024).clamp(1, MAX_QUEUED_DECODE_KIB) as u32;
    let queued = DECODE_QUEUE_KIB
        .clone()
        .acquire_many_owned(queued_kib)
        .await
        .expect("decode queue semaphore");
    drop(loading);
    let permit = crate::image_view::DECODERS
        .clone()
        .acquire_owned()
        .await
        .expect("decoder semaphore");
    tokio::task::spawn_blocking(move || -> anyhow::Result<_> {
        let _permit = permit;
        let _queued = queued;
        let ((width, height), preview) = if crate::svg::looks_like_xml(&bytes) {
            let tree = crate::svg::parse(&bytes)?;
            let size = crate::svg::viewer_dimensions(&tree);
            dimensions(size);
            let bounds = Size::new(MAX_PREVIEW_WIDTH, MAX_PREVIEW_HEIGHT);
            (size, crate::svg::render(&tree, bounds, 1.)?)
        } else {
            let (decoded, _) = radar_core::media::decode_image(&bytes)?;
            let preview = decoded.thumbnail(MAX_PREVIEW_WIDTH as u32, MAX_PREVIEW_HEIGHT as u32);
            ((decoded.width(), decoded.height()), preview.into_rgba8())
        };
        Ok(Arc::new(Loaded {
            link,
            url,
            bytes: Arc::new(bytes),
            width,
            height,
            preview_bytes: preview.len(),
            preview: image::Handle::from_rgba(
                preview.width(),
                preview.height(),
                preview.into_raw(),
            ),
        }))
    })
    .await
    .map_err(|e| e.to_string())?
    .map_err(|e| format!("{e:#}"))
}

pub fn urls(
    items: &[iced::widget::markdown::Item],
    first_item: usize,
) -> HashMap<String, (usize, usize)> {
    let mut urls = HashMap::new();
    for (index, item) in items.iter().enumerate() {
        let mut leaf = 0;
        crate::message_window::visit_leaves(std::slice::from_ref(item), &mut |item| {
            if let iced::widget::markdown::Item::Image { url, .. } = item {
                urls.insert(url.clone(), (first_item + index, leaf));
            }
            leaf += 1;
        });
    }
    urls
}

#[cfg(test)]
mod tests {
    use super::*;
    use iced::{futures::StreamExt, widget::markdown};

    async fn finish(cache: &mut Cache, task: Task<Message>) {
        if let Some(mut stream) = iced_runtime::task::into_stream(task) {
            while let Some(action) = stream.next().await {
                if let iced_runtime::Action::Output(message) = action {
                    cache.update(message);
                }
            }
        }
    }
    fn one_url() -> HashMap<String, LinkPosition> {
        HashMap::from([("image.gif".into(), (0, (0, 0)))])
    }

    #[tokio::test]
    async fn previews_reload_sources_retry_failures_and_reject_stale_session_results() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("image.gif");
        std::fs::write(&path, include_bytes!("fixtures/media.gif")).unwrap();
        let mut cache = Cache::default();
        let mut recent = RecentPreviews::default();
        let task = cache.prepare(&mut recent, Some(("first", dir.path())), one_url());
        let stale_generation = cache.slots["image.gif"].generation;
        finish(&mut cache, task).await;
        let loaded = cache.loaded("image.gif").unwrap();
        assert_eq!(&*loaded.bytes, include_bytes!("fixtures/media.gif"));
        assert_eq!((loaded.width, loaded.height), (96, 64));
        let task = cache.prepare(&mut recent, Some(("first", dir.path())), one_url());
        if let Some(mut stream) = iced_runtime::task::into_stream(task) {
            assert!(
                stream.next().await.is_none(),
                "visible images must not refetch on every layout"
            );
        }
        let _ = cache.prepare(&mut recent, Some(("first", dir.path())), HashMap::new());
        std::fs::remove_file(&path).unwrap();
        let hit = cache.prepare(&mut recent, Some(("first", dir.path())), one_url());
        assert!(iced_runtime::task::into_stream(hit).is_none());
        assert!(Arc::ptr_eq(&cache.loaded("image.gif").unwrap(), &loaded));
        let _ = cache.prepare(&mut recent, Some(("first", dir.path())), HashMap::new());
        let task = cache.prepare(&mut recent, Some(("second", dir.path())), one_url());
        cache.update(Message::Loaded {
            url: "image.gif".into(),
            generation: stale_generation,
            result: Ok(loaded),
        });
        assert!(cache.slots["image.gif"].result.is_none());
        finish(&mut cache, task).await;
        assert!(cache.slots["image.gif"].result.as_ref().unwrap().is_err());
        std::fs::write(&path, include_bytes!("fixtures/media.gif")).unwrap();
        cache.retry("image.gif");
        let task = cache.prepare(&mut recent, Some(("second", dir.path())), one_url());
        finish(&mut cache, task).await;
        assert!(cache.loaded("image.gif").is_some());
        let _ = cache.prepare(&mut recent, None, HashMap::new());
        assert!(cache.slots.is_empty());
        let task = cache.prepare(&mut recent, Some(("second", dir.path())), one_url());
        let _ = cache.prepare(&mut recent, None, HashMap::new());
        finish(&mut cache, task).await;
        assert!(cache.slots.is_empty());
    }

    #[tokio::test]
    async fn a_later_link_bypasses_the_offscreen_preview_and_scroll_back_keeps_the_replacement() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("plot.png");
        let original = include_bytes!("fixtures/media.png");
        let replacement = include_bytes!("fixtures/large-transparent.png");
        let session = Some(("chat", dir.path()));
        let mut cache = Cache::default();
        let mut recent = RecentPreviews::default();
        let link = |item| HashMap::from([("plot.png".into(), (0, (item, 0)))]);
        for (item, bytes) in [(2, original.as_slice()), (5, replacement.as_slice())] {
            std::fs::write(&path, bytes).unwrap();
            let task = cache.prepare(&mut recent, session, link(item));
            finish(&mut cache, task).await;
            assert_eq!(cache.loaded("plot.png").unwrap().bytes.as_slice(), bytes);
            let _ = cache.prepare(&mut recent, session, HashMap::new());
        }
        std::fs::remove_file(path).unwrap();
        for item in [2, 5] {
            let task = cache.prepare(&mut recent, session, link(item));
            finish(&mut cache, task).await;
            assert_eq!(
                cache.loaded("plot.png").unwrap().bytes.as_slice(),
                replacement
            );
        }
    }

    #[tokio::test]
    async fn preview_dimensions_arrive_before_the_image_body_finishes() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        {
            let bytes = include_bytes!("fixtures/media.gif");
            let split = bytes.len() - 1;
            assert_eq!(
                radar_core::media::image_dimensions(&bytes[..split]).unwrap(),
                (96, 64)
            );
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let url = format!("http://{}/image.gif", listener.local_addr().unwrap());
            let (release, blocked) = tokio::sync::oneshot::channel();
            let server = tokio::spawn(async move {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut request = Vec::new();
                while !request.ends_with(b"\r\n\r\n") {
                    request.push(socket.read_u8().await.unwrap());
                }
                socket
                    .write_all(
                        format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n", bytes.len())
                            .as_bytes(),
                    )
                    .await
                    .unwrap();
                socket.write_all(&bytes[..split]).await.unwrap();
                blocked.await.unwrap();
                socket.write_all(&bytes[split..]).await.unwrap();
            });
            let dir = tempfile::tempdir().unwrap();
            let mut cache = Cache::default();
            let mut recent = RecentPreviews::default();
            let task = cache.prepare(
                &mut recent,
                Some(("session", dir.path())),
                HashMap::from([(url.clone(), (0, (0, 0)))]),
            );
            let mut stream = iced_runtime::task::into_stream(task).unwrap();
            let first = stream.next().await.unwrap();
            let iced_runtime::Action::Output(message) = first else {
                panic!("expected image metadata")
            };
            assert!(matches!(
                &message,
                Message::Dimensions {
                    dimensions: (96, 64),
                    ..
                }
            ));
            cache.update(message);
            assert_eq!(cache.slots[&url].dimensions, Some((96, 64)));
            assert!(cache.loaded(&url).is_none());
            release.send(()).unwrap();
            while let Some(action) = stream.next().await {
                if let iced_runtime::Action::Output(message) = action {
                    cache.update(message);
                }
            }
            assert_eq!(cache.loaded(&url).unwrap().bytes.as_slice(), bytes);
            server.await.unwrap();
        };
    }

    fn layout(cache: &Cache, width: f32) -> (iced::Rectangle, f32) {
        use iced::advanced::{layout, widget::Tree};
        let renderer = crate::test_renderer::new(16.);
        let mut element: Element<'_, crate::ui::Message> =
            iced::widget::column![cache.view("image.gif"), space().height(13)]
                .spacing(7)
                .into();
        let mut tree = Tree::new(element.as_widget());
        let node = element.as_widget_mut().layout(
            &mut tree,
            &renderer,
            &layout::Limits::new(Size::ZERO, Size::new(width, f32::INFINITY)),
        );
        (
            node.children()[0].children()[0].bounds(),
            node.children()[1].bounds().y,
        )
    }

    #[test]
    fn metadata_placeholder_loaded_error_and_retry_have_identical_layout_at_each_width() {
        for dimensions in [(1200, 600), (300, 1200), (6000, 100), (48, 32)] {
            let mut cache = Cache::default();
            let mut recent = RecentPreviews::default();
            let _task = cache.prepare(
                &mut recent,
                Some(("session", Path::new("/workspace"))),
                one_url(),
            );
            let generation = cache.slots["image.gif"].generation;
            cache.update(Message::Dimensions {
                url: "image.gif".into(),
                generation,
                dimensions,
            });
            let wide = layout(&cache, 700.);
            let narrow_width = wide.0.width / 2.;
            let loading = [wide, layout(&cache, narrow_width)];
            for (actual, available) in loading.iter().zip([700., narrow_width]) {
                let width_limit = available.min(MAX_PREVIEW_WIDTH).min(dimensions.0 as f32);
                assert!(actual.0.width > 0. && actual.0.width <= width_limit + 0.001);
                assert!(actual.0.height > 0. && actual.0.height <= MAX_PREVIEW_HEIGHT + 0.001);
                assert!(
                    (actual.0.width - width_limit).abs() < 0.001
                        || (actual.0.height - MAX_PREVIEW_HEIGHT).abs() < 0.001,
                    "the preview fills its constraining axis"
                );
                assert!(
                    (actual.0.width / actual.0.height - dimensions.0 as f32 / dimensions.1 as f32)
                        .abs()
                        < 0.001
                );
                assert!((actual.1 - actual.0.height - 7.).abs() < 0.001);
            }
            assert!(loading[1].0.width < loading[0].0.width);
            assert!(loading[1].0.height < loading[0].0.height);
            cache.update(Message::Loaded {
                url: "image.gif".into(),
                generation,
                result: Ok(Arc::new(Loaded {
                    link: (0, (0, 0)),
                    url: "image.gif".into(),
                    bytes: Arc::new(vec![]),
                    width: dimensions.0,
                    height: dimensions.1,
                    preview: image::Handle::from_rgba(1, 1, vec![255; 4]),
                    preview_bytes: 4,
                })),
            });
            assert_eq!(
                [layout(&cache, 700.), layout(&cache, narrow_width)],
                loading
            );
            cache.update(Message::Loaded {
                url: "image.gif".into(),
                generation,
                result: Err("Source disappeared".into()),
            });
            assert_eq!(
                [layout(&cache, 700.), layout(&cache, narrow_width)],
                loading
            );
            let mut renderer = crate::test_renderer::new(16.);
            let mut ui = iced_runtime::UserInterface::build(
                cache.view("image.gif"),
                Size::new(narrow_width, 800.),
                iced_runtime::user_interface::Cache::default(),
                &mut renderer,
            );
            let mut messages = Vec::new();
            ui.update(
                &[
                    iced::Event::Mouse(iced::mouse::Event::ButtonPressed(
                        iced::mouse::Button::Left,
                    )),
                    iced::Event::Mouse(iced::mouse::Event::ButtonReleased(
                        iced::mouse::Button::Left,
                    )),
                ],
                iced::mouse::Cursor::Available(iced::Point::new(
                    loading[1].0.center_x(),
                    loading[1].0.center_y(),
                )),
                &mut renderer,
                &mut iced::advanced::clipboard::Null,
                &mut messages,
            );
            assert!(
                matches!(messages.as_slice(), [crate::ui::Message::RetryMarkdownImage(url)] if url == "image.gif")
            );
            cache.retry("image.gif");
            let _task = cache.prepare(
                &mut recent,
                Some(("session", Path::new("/workspace"))),
                one_url(),
            );
            assert_eq!(
                [layout(&cache, 700.), layout(&cache, narrow_width)],
                loading
            );
        }
    }

    #[tokio::test]
    async fn geometry_survives_session_eviction_without_reusing_pixels_or_other_workspaces() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("image.gif"),
            include_bytes!("fixtures/media.gif"),
        )
        .unwrap();
        let mut cache = Cache::default();
        let mut recent = RecentPreviews::default();
        let task = cache.prepare(&mut recent, Some(("first", dir.path())), one_url());
        let old = cache.slots["image.gif"].generation;
        finish(&mut cache, task).await;
        assert!(cache.loaded("image.gif").is_some());
        let expected = layout(&cache, 500.);
        let _task = cache.prepare(&mut recent, None, HashMap::new());
        let _task = cache.prepare(&mut recent, Some(("second", dir.path())), one_url());
        assert_eq!(layout(&cache, 500.), expected);
        assert!(
            cache.loaded("image.gif").is_none(),
            "source must still be reloaded"
        );
        let _task = cache.prepare(
            &mut recent,
            Some(("third", Path::new("/workspace/b"))),
            one_url(),
        );
        assert!(cache.slots["image.gif"].dimensions.is_none());
        cache.update(Message::Dimensions {
            url: "image.gif".into(),
            generation: old,
            dimensions: (300, 900),
        });
        assert!(
            cache.slots["image.gif"].dimensions.is_none(),
            "stale metadata cannot cross sessions"
        );
        let generation = cache.slots["image.gif"].generation;
        cache.update(Message::Dimensions {
            url: "image.gif".into(),
            generation,
            dimensions: (50, 150),
        });
        let _task = cache.prepare(&mut recent, None, HashMap::new());
        let _task = cache.prepare(&mut recent, Some(("first", dir.path())), one_url());
        assert_eq!(layout(&cache, 500.), expected);
    }

    #[test]
    fn retained_originals_are_bounded_across_images_and_eviction_allows_retry() {
        let mut cache = Cache::default();
        let mut recent = RecentPreviews::default();
        let urls: HashMap<_, _> = ["a", "b", "c", "d"]
            .map(|url| (url.to_owned(), (0, (0, 0))))
            .into();
        let _task = cache.prepare(
            &mut recent,
            Some(("session", Path::new("/workspace"))),
            urls.clone(),
        );
        let per_image = radar_core::media::MAX_ANIMATION_BYTES / 3;
        let bytes = Arc::new(Vec::new());
        let loaded = |url: &str| {
            Arc::new(Loaded {
                link: (0, (0, 0)),
                url: url.into(),
                bytes: bytes.clone(),
                width: 1,
                height: 1,
                preview: image::Handle::from_rgba(1, 1, vec![255; 4]),
                preview_bytes: per_image,
            })
        };
        for url in ["a", "b", "c", "d"] {
            cache.update(Message::Loaded {
                url: url.into(),
                generation: cache.slots[url].generation,
                result: Ok(loaded(url)),
            });
        }
        for url in ["a", "b", "c"] {
            assert!(cache.loaded(url).is_some());
        }
        assert!(cache.loaded("d").is_none());
        assert!(cache.slots["d"].result.as_ref().unwrap().is_err());
        let _task = cache.prepare(
            &mut recent,
            Some(("session", Path::new("/workspace"))),
            urls.into_iter().filter(|(url, _)| url != "a").collect(),
        );
        assert!(
            recent.take_markdown("a").is_none(),
            "oversized offscreen image"
        );
        cache.retry("d");
        let _task = cache.prepare(
            &mut recent,
            Some(("session", Path::new("/workspace"))),
            ["b", "c", "d"]
                .map(|url| (url.to_owned(), (0, (0, 0))))
                .into(),
        );
        cache.update(Message::Loaded {
            url: "d".into(),
            generation: cache.slots["d"].generation,
            result: Ok(loaded("d")),
        });
        assert!(cache.loaded("d").is_some());
    }

    #[test]
    fn offscreen_budget_counts_both_markdown_originals_and_saved_pixels() {
        let mut recent = RecentPreviews::default();
        let handle = image::Handle::from_rgba(1, 1, vec![1; 4]);
        let bytes = vec![0; 4];
        let preview_bytes = 64 * 1024 * 1024 - bytes.capacity();
        let large = Arc::new(Loaded {
            link: (0, (0, 0)),
            url: "large".into(),
            bytes: Arc::new(bytes),
            width: 1,
            height: 1,
            preview: handle.clone(),
            preview_bytes,
        });
        recent.store_saved("old".into(), handle.clone());
        recent.store_markdown(large);
        assert!(recent.take_saved(Path::new("old")).is_none());
        let hit = recent.take_markdown("large").unwrap();
        recent.store_saved("new".into(), handle.clone());
        assert_eq!(
            recent.take_saved(Path::new("new")).unwrap().id(),
            handle.id()
        );
        recent.store_markdown(hit);
        recent.store_saved("new".into(), handle);
        assert!(recent.take_markdown("large").is_none());
    }

    #[test]
    fn discovers_nested_and_reference_images_but_not_links_or_code() {
        use std::collections::HashSet;
        let content = markdown::Content::parse(
            "![first](one.png)\n\n> ![quote](two.png)\n\n- ![list][ref]\n\n[ref]: three.png\n\n| image | other |\n| --- | --- |\n| ![table](four.png) | [link](not-image.png) |\n\n`![code](ignored.png)`\n",
        );
        assert_eq!(
            urls(content.items(), 0).into_keys().collect::<HashSet<_>>(),
            HashSet::from(["one.png", "two.png", "three.png", "four.png"].map(str::to_owned))
        );
        let mut streaming = markdown::Content::parse("![x](old.png)");
        streaming.push_str(" extra\n\n![new](new.png)");
        assert_eq!(
            urls(streaming.items(), 0)
                .into_keys()
                .collect::<HashSet<_>>(),
            HashSet::from(["old.png", "new.png"].map(str::to_owned))
        );
    }
}
