use iced::{
    Color, Element, Event, Length, Rectangle, Size,
    advanced::{
        Clipboard, Layout, Shell, Widget,
        graphics::{
            color,
            mesh::{self, Renderer as _},
        },
        layout, renderer,
        svg::{self, Renderer as _},
        widget::{Tree, tree},
    },
    mouse,
    time::Instant,
    widget::{row, text, tooltip},
    window,
};

#[derive(Clone, Copy, Debug)]
pub enum Icon {
    Activity,
    SlidersHorizontal,
    CalendarDays,
    MessagesSquare,
    MessageSquare,
    Wrench,
    File,
    FileText,
    Clapperboard,
    Music,
    Mic,
    StopRecording,
    FileCode,
    Sheet,
    Presentation,
    Image,
    Globe,
    Ellipsis,
    Panels,
    Pin,
    PinFilled,
    Pencil,
    GitFork,
    Diff,
    Scissors,
    Quote,
    Paste,
    Redo2,
    SelectAll,
    Copy,
    Trash2,
    Archive,
    ArchiveRestore,
    Search,
    X,
    Plus,
    Bot,
    BookOpen,
    Map,
    Settings,
    SettingsInRings,
    Star,
    StarFilled,
    Moon,
    Sun,
    ChevronRight,
    ChevronDown,
    ChevronUp,
    ArrowLeft,
    ArrowRight,
    ArrowDown,
    ArrowUp,
    ArrowUpRight,
    Square,
    Play,
    Pause,
    Clock,
    Check,
    Zap,
    Undo2,
    Folder,
    Monitor,
    Briefcase,
    Download,
    CornerDownLeft,
    FolderPlus,
    FolderOpen,
    User,
    LogIn,
    LogOut,
    RotateCcw,
    RefreshCw,
    LoaderCircle,
    Info,
    CircleAlert,
    MessageCircleQuestionMark,
    MessageCircleCheck,
}

impl Icon {
    fn glyph(self) -> Glyph {
        macro_rules! asset {
            ($file:literal) => { asset!(bytes: include_bytes!($file).as_slice()) };
            (bytes: $bytes:expr) => {{
                static HANDLE: std::sync::OnceLock<svg::Handle> = std::sync::OnceLock::new();
                HANDLE
                    .get_or_init(|| svg::Handle::from_memory($bytes))
                    .clone()
            }};
        }
        Glyph::Svg(match self {
            Self::Activity => asset!("icons/activity.svg"),
            Self::SlidersHorizontal => asset!("icons/sliders-horizontal.svg"),
            Self::CalendarDays => asset!("icons/calendar-days.svg"),
            Self::MessagesSquare => asset!("icons/messages-square.svg"),
            Self::MessageSquare => asset!("icons/message-square.svg"),
            Self::Wrench => asset!("icons/wrench.svg"),
            Self::File => asset!("icons/file.svg"),
            Self::FileText => asset!("icons/file-text.svg"),
            Self::Clapperboard => asset!("icons/clapperboard.svg"),
            Self::StopRecording => asset!("icons/stop-recording.svg"),
            Self::Mic => asset!("icons/mic.svg"),
            Self::Music => asset!("icons/music-2.svg"),
            Self::FileCode => asset!("icons/file-code-2.svg"),
            Self::Sheet => asset!("icons/sheet.svg"),
            Self::Presentation => asset!("icons/presentation.svg"),
            Self::Image => asset!("icons/image.svg"),
            Self::Panels => asset!("icons/panels.svg"),
            Self::Pin => asset!("icons/pin.svg"),
            Self::PinFilled => asset!("icons/pin-filled.svg"),
            Self::Ellipsis => asset!("icons/ellipsis.svg"),
            Self::Globe => asset!("icons/globe.svg"),
            Self::Diff => asset!("icons/diff.svg"),
            Self::GitFork => asset!("icons/git-fork.svg"),
            Self::Pencil => asset!("icons/pencil.svg"),
            Self::Scissors => asset!("icons/scissors.svg"),
            Self::Quote => asset!("icons/quote.svg"),
            Self::Paste => asset!("icons/clipboard-paste.svg"),
            Self::Redo2 => asset!("icons/redo-2.svg"),
            Self::SelectAll => asset!("icons/square-dashed.svg"),
            Self::Copy => asset!("icons/copy.svg"),
            Self::Trash2 => asset!("icons/trash-2.svg"),
            Self::Archive => asset!("icons/archive.svg"),
            Self::ArchiveRestore => asset!("icons/archive-restore.svg"),
            Self::Search => asset!("icons/search.svg"),
            Self::X => asset!("icons/x.svg"),
            Self::Plus => asset!("icons/plus.svg"),
            Self::BookOpen => asset!("icons/book-open.svg"),
            Self::Map => asset!("icons/map.svg"),
            Self::Bot => asset!("icons/bot.svg"),
            Self::Settings => asset!("icons/settings.svg"),
            Self::SettingsInRings => asset!(bytes: concat!(
                r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="-10 -10 44 44">"#,
                include_str!("icons/settings.svg"),
                "</svg>"
            ).as_bytes()),
            Self::Star => asset!("icons/star.svg"),
            Self::StarFilled => asset!("icons/star-filled.svg"),
            Self::Moon => asset!("icons/moon.svg"),
            Self::Sun => asset!("icons/sun.svg"),
            Self::ChevronRight => asset!("icons/chevron-right.svg"),
            Self::ChevronDown => asset!("icons/chevron-down.svg"),
            Self::ChevronUp => asset!("icons/chevron-up.svg"),
            Self::ArrowLeft => asset!("icons/arrow-left.svg"),
            Self::ArrowRight => asset!("icons/arrow-right.svg"),
            Self::ArrowDown => asset!("icons/arrow-down.svg"),
            Self::ArrowUp => asset!("icons/arrow-up.svg"),
            Self::ArrowUpRight => asset!("icons/arrow-up-right.svg"),
            Self::Square => asset!("icons/square.svg"),
            Self::Play => asset!("icons/play.svg"),
            Self::Pause => asset!("icons/pause.svg"),
            Self::Zap => asset!("icons/zap.svg"),
            Self::Clock => asset!("icons/clock.svg"),
            Self::Check => asset!("icons/check.svg"),
            Self::Undo2 => asset!("icons/undo-2.svg"),
            Self::Folder => asset!("icons/folder.svg"),
            Self::Monitor => asset!("icons/monitor.svg"),
            Self::Briefcase => asset!("icons/briefcase.svg"),
            Self::Download => asset!("icons/download.svg"),
            Self::CornerDownLeft => asset!("icons/corner-down-left.svg"),
            Self::FolderPlus => asset!("icons/folder-plus.svg"),
            Self::User => asset!("icons/user.svg"),
            Self::FolderOpen => asset!("icons/folder-open.svg"),
            Self::LogIn => asset!("icons/log-in.svg"),
            Self::LogOut => asset!("icons/log-out.svg"),
            Self::RotateCcw => asset!("icons/rotate-ccw.svg"),
            Self::RefreshCw => asset!("icons/refresh-cw.svg"),
            Self::LoaderCircle => return Glyph::LoaderCircle,
            Self::Info => asset!("icons/info.svg"),
            Self::MessageCircleQuestionMark => asset!("icons/message-circle-question-mark.svg"),
            Self::MessageCircleCheck => asset!("icons/message-circle-check.svg"),
            Self::CircleAlert => asset!("icons/circle-alert.svg"),
        })
    }

    pub fn view<'a, Message: 'a>(self, size: f32) -> Element<'a, Message> {
        self.spinning(size, false)
    }

    pub fn spinning<'a, Message: 'a>(self, size: f32, spinning: bool) -> Element<'a, Message> {
        Element::new(IconWidget {
            glyph: self.glyph(),
            size,
            color: None,
            motion: if spinning {
                Motion::Rotate
            } else {
                Motion::Still
            },
        })
    }

    pub fn loader_after<'a, Message: 'a>(
        self,
        size: f32,
        deadline: Instant,
    ) -> Element<'a, Message> {
        Element::new(IconWidget {
            glyph: self.glyph(),
            size,
            color: None,
            motion: Motion::LoaderAfter(deadline),
        })
    }

    pub fn colored<'a, Message: 'a>(self, size: f32, color: Color) -> Element<'a, Message> {
        Element::new(IconWidget {
            glyph: self.glyph(),
            size,
            color: Some(color),
            motion: Motion::Still,
        })
    }

    pub fn label<'a, Message: 'a>(
        self,
        label: impl Into<iced::widget::Text<'a>>,
        size: f32,
    ) -> Element<'a, Message> {
        row![self.view(16.), label.into().size(size)]
            .spacing(8)
            .align_y(iced::Center)
            .into()
    }
}

pub fn tip<'a, Message: 'a>(
    control: impl Into<Element<'a, Message>>,
    label: &'a str,
) -> Element<'a, Message> {
    tooltip(control, text(label).size(12), tooltip::Position::Bottom)
        .style(crate::theme::footer_surface)
        .into()
}

enum Glyph {
    Svg(svg::Handle),
    LoaderCircle,
}

enum Motion {
    Still,
    Rotate,
    LoaderAfter(Instant),
}

struct IconWidget {
    glyph: Glyph,
    size: f32,
    color: Option<Color>,
    motion: Motion,
}

impl<Message> Widget<Message, iced::Theme, iced::Renderer> for IconWidget {
    fn tag(&self) -> tree::Tag {
        if matches!(self.motion, Motion::Rotate) {
            tree::Tag::of::<Instant>()
        } else {
            tree::Tag::stateless()
        }
    }

    fn state(&self) -> tree::State {
        if matches!(self.motion, Motion::Rotate) {
            tree::State::new(Instant::now())
        } else {
            tree::State::None
        }
    }

    fn update(
        &mut self,
        _tree: &mut Tree,
        event: &Event,
        layout: Layout<'_>,
        _cursor: mouse::Cursor,
        _renderer: &iced::Renderer,
        _clipboard: &mut dyn Clipboard,
        shell: &mut Shell<'_, Message>,
        viewport: &Rectangle,
    ) {
        if let Event::Window(window::Event::RedrawRequested(now)) = event {
            let redraw = match self.motion {
                Motion::Still => return,
                Motion::LoaderAfter(at) if *now < at => window::RedrawRequest::At(at),
                Motion::LoaderAfter(_) | Motion::Rotate => window::RedrawRequest::NextFrame,
            };
            if layout.bounds().intersects(viewport) {
                shell.request_redraw_at(redraw);
            }
        }
    }

    fn size(&self) -> Size<Length> {
        Size::new(Length::Fixed(self.size), Length::Fixed(self.size))
    }

    fn layout(
        &mut self,
        _tree: &mut Tree,
        _renderer: &iced::Renderer,
        limits: &layout::Limits,
    ) -> layout::Node {
        layout::Node::new(limits.resolve(self.size, self.size, Size::ZERO))
    }

    fn draw(
        &self,
        tree: &Tree,
        renderer: &mut iced::Renderer,
        _theme: &iced::Theme,
        style: &renderer::Style,
        layout: Layout<'_>,
        _cursor: mouse::Cursor,
        viewport: &Rectangle,
    ) {
        let color = self.color.unwrap_or(style.text_color);
        let (glyph, elapsed) = match self.motion {
            Motion::LoaderAfter(at) => match Instant::now().checked_duration_since(at) {
                Some(elapsed) => (&Glyph::LoaderCircle, elapsed),
                None => (&self.glyph, iced::time::Duration::ZERO),
            },
            Motion::Rotate => (&self.glyph, tree.state.downcast_ref::<Instant>().elapsed()),
            Motion::Still => (&self.glyph, iced::time::Duration::ZERO),
        };
        glyph.draw(
            renderer,
            layout.bounds(),
            *viewport,
            color,
            elapsed.as_secs_f32().fract() * std::f32::consts::TAU,
        );
    }
}

impl Glyph {
    fn draw(
        &self,
        renderer: &mut iced::Renderer,
        bounds: Rectangle,
        viewport: Rectangle,
        tint: Color,
        angle: f32,
    ) {
        match self {
            Self::Svg(handle) => {
                let svg = svg::Svg::new(handle.clone())
                    .color(Color { a: 1., ..tint })
                    .opacity(tint.a)
                    .rotation(angle);
                renderer.draw_svg(svg, bounds, viewport);
            }
            Self::LoaderCircle => {
                if let Some(clip) = bounds.intersection(&viewport) {
                    draw_loader_circle(renderer, bounds, clip, tint, angle);
                }
            }
        }
    }
}

fn loader_unit_geometry() -> &'static (Vec<[f32; 2]>, Vec<u32>) {
    static UNIT: std::sync::LazyLock<(Vec<[f32; 2]>, Vec<u32>)> = std::sync::LazyLock::new(|| {
        use std::f32::consts::{FRAC_PI_2, TAU};
        const ARC_SEGMENTS: u32 = 40;
        const CAP_SEGMENTS: u32 = 4;
        const SWEEP: f32 = TAU * 0.8;
        let half_stroke = 1. / 24.;
        let radius = 9. * half_stroke;
        let sections = (ARC_SEGMENTS + 1 + 2 * CAP_SEGMENTS) as usize;
        let mut points = Vec::with_capacity(2 * sections);
        let mut indices = Vec::with_capacity(6 * (sections - 1));

        let mut section = |theta: f32, cap: f32| {
            let (sin, cos) = theta.sin_cos();
            let (along, across) = cap.sin_cos();
            let i = points.len() as u32;
            for r in [radius - across * half_stroke, radius + across * half_stroke] {
                points.push([
                    r * cos - along * half_stroke * sin,
                    r * sin + along * half_stroke * cos,
                ]);
            }
            if i > 0 {
                indices.extend_from_slice(&[i - 2, i - 1, i, i, i - 1, i + 1]);
            }
        };
        for i in (1..=CAP_SEGMENTS).rev() {
            section(0., -FRAC_PI_2 * i as f32 / CAP_SEGMENTS as f32);
        }
        for i in 0..=ARC_SEGMENTS {
            section(SWEEP * i as f32 / ARC_SEGMENTS as f32, 0.);
        }
        for i in 1..=CAP_SEGMENTS {
            section(SWEEP, FRAC_PI_2 * i as f32 / CAP_SEGMENTS as f32);
        }
        (points, indices)
    });
    &UNIT
}

fn draw_loader_circle(
    renderer: &mut iced::Renderer,
    bounds: Rectangle,
    clip: Rectangle,
    tint: Color,
    angle: f32,
) {
    let (points, unit_indices) = loader_unit_geometry();
    let scale = bounds.width.min(bounds.height);
    let center = bounds.center();
    let (sin, cos) = angle.sin_cos();
    let color = color::pack(tint);
    let vertices = points
        .iter()
        .map(|&[px, py]| mesh::SolidVertex2D {
            position: [
                center.x + scale * (px * cos - py * sin),
                center.y + scale * (px * sin + py * cos),
            ],
            color,
        })
        .collect();
    renderer.draw_mesh(mesh::Mesh::Solid {
        buffers: mesh::Indexed {
            vertices,
            indices: unit_indices.clone(),
        },
        transformation: iced::Transformation::IDENTITY,
        clip_bounds: clip,
    });
}
