use crate::conversation_find::Paint;
use crate::pointer_input::Press;
use crate::scrollbar::horizontal;
use crate::theme;
use crate::ui::text_menu::Target;
use crate::ui::{
    Message,
    copy::{EntryCopy, Part},
};
use iced::{
    Color, Element, Event, Font, Length, Pixels, Point, Rectangle, Size, Vector,
    advanced::{
        Clipboard, Layout, Renderer as _, Shell, Widget,
        graphics::text::cosmic_text,
        layout, mouse, renderer,
        text::{self, Paragraph as _, Span},
        widget::{Operation, Tree, tree},
    },
    widget::{column, container, hover, markdown},
};
use std::{
    cell::{Cell, RefCell},
    ops::Range,
    rc::Rc,
    sync::Arc,
};
use unicode_segmentation::UnicodeSegmentation;

type Paragraph = <iced::Renderer as text::Renderer>::Paragraph;
pub type Shared = Rc<RefCell<Selection>>;

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct Position {
    pub entry: usize,
    pub block: usize,
    pub byte: usize,
}

#[derive(Default)]
pub struct Selection {
    pub anchor: Option<Position>,
    pub focus: Option<Position>,
    pub dragging: bool,
    moved: bool,
    candidate: Option<MotionCandidate>,
    last_click: Option<(mouse::Click, Position)>,
    granularity: Granularity,
    origin: Option<(Position, Position)>,
    pressed_at: Option<Position>,
}
struct MotionCandidate {
    at: Position,
    unit: (Position, Position),
    distance: f32,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Granularity {
    #[default]
    Character,
    Word,
    Paragraph,
}

#[derive(Default)]
pub struct TextUnits {
    words: Vec<Range<usize>>,
    paragraphs: Vec<Range<usize>>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Paragraphs {
    Block,
    BlankLines,
    Lines,
}

pub fn hard_break(c: char) -> bool {
    matches!(
        c,
        '\n' | '\r' | '\u{1c}'..='\u{1e}' | '\u{85}' | '\u{2028}' | '\u{2029}'
    )
}

pub fn hard_lines(text: &str) -> impl Iterator<Item = Range<usize>> + '_ {
    let mut breaks = text
        .match_indices(hard_break)
        .chain(std::iter::once((text.len(), "")))
        .peekable();
    let mut start = 0;
    std::iter::from_fn(move || {
        let (end, sep) = breaks.next()?;
        let line = start..end;
        start = end + sep.len();
        if sep == "\r" && breaks.next_if_eq(&(start, "\n")).is_some() {
            start += 1;
        }
        Some(line)
    })
}

impl TextUnits {
    fn new(text: &str, offset: usize, paragraphs: Paragraphs) -> Self {
        let words = text
            .split_word_bound_indices()
            .map(|(start, word)| offset + start..offset + start + word.len())
            .collect();
        let lines = hard_lines(text);
        let paragraphs = match paragraphs {
            Paragraphs::Block => std::iter::once(0..text.len()).collect(),
            Paragraphs::Lines => lines.collect(),
            Paragraphs::BlankLines => {
                let mut result: Vec<Range<usize>> = Vec::new();
                let mut previous_blank = true;
                for line in lines {
                    let blank = text[line.clone()].trim().is_empty();
                    if !blank && !previous_blank {
                        result.last_mut().expect("preceding paragraph").end = line.end;
                    } else {
                        result.push(line);
                    }
                    previous_blank = blank;
                }
                result
            }
        }
        .into_iter()
        .map(|range| offset + range.start..offset + range.end)
        .collect();
        Self { words, paragraphs }
    }

    pub fn lines(text: &str) -> Self {
        Self::new(text, 0, Paragraphs::Lines)
    }

    fn range(&self, byte: usize, granularity: Granularity) -> Range<usize> {
        let ranges = match granularity {
            Granularity::Character => return byte..byte,
            Granularity::Word => &self.words,
            Granularity::Paragraph => &self.paragraphs,
        };
        let index = ranges.partition_point(|range| range.start <= byte);
        index
            .checked_sub(1)
            .map_or(byte..byte, |i| ranges[i].clone())
    }
}

impl Selection {
    pub fn clear(&mut self) {
        *self = Self::default();
    }
    pub fn begin_press(&mut self) {
        let previous = self.last_click;
        self.clear();
        self.last_click = previous;
    }
    pub fn finish_press(&mut self) {
        if !self.dragging {
            self.clear();
        }
    }
    pub fn range(&self) -> Option<(Position, Position)> {
        let (a, b) = (self.anchor?, self.focus?);
        (a != b).then_some((a.min(b), a.max(b)))
    }
    pub fn append_markdown(
        &mut self,
        entry: usize,
        content: &mut markdown::Content,
        suffix: &str,
        style: markdown::Style,
    ) -> usize {
        let Some((a, b)) = self.anchor.zip(self.focus) else {
            return content.push_str(suffix);
        };
        let (start, end) = (a.min(b), a.max(b));
        if end.entry != entry {
            self.invalidate_entry(entry);
            return content.push_str(suffix);
        }
        let first = if start.entry == entry { start.block } else { 0 };
        let selected = |content: &markdown::Content| {
            let mut blocks = Vec::new();
            crate::message_window::collect_text(
                content.items(),
                style,
                first..end.block + 1,
                &mut blocks,
            );
            let last = blocks.get_mut(end.block - first)?;
            last.get(..end.byte)?;
            last.truncate(end.byte);
            Some(blocks)
        };
        let before = selected(content);
        let from = content.push_str(suffix);
        if before.is_none() || selected(content) != before {
            self.clear();
        }
        from
    }
    pub fn invalidate_entry(&mut self, entry: usize) {
        if let (Some(a), Some(b)) = (self.anchor, self.focus)
            && (a.entry.min(b.entry)..=a.entry.max(b.entry)).contains(&entry)
        {
            self.clear();
        }
    }
    fn start(&mut self, at: Position) {
        self.anchor = Some(at);
        self.focus = Some(at);
        self.dragging = true;
        self.moved = false;
        self.pressed_at = Some(at);
        self.granularity = Granularity::Character;
        self.origin = None;
    }
    fn press(
        &mut self,
        at: Position,
        point: Point,
        unit: impl FnOnce(Granularity) -> Range<usize>,
    ) {
        let previous = self
            .last_click
            .filter(|(_, previous)| previous.entry == at.entry && previous.block == at.block);
        let click = mouse::Click::new(point, mouse::Button::Left, previous.map(|(click, _)| click));
        self.start(at);
        self.last_click = Some((click, at));
        self.granularity = match click.kind() {
            mouse::click::Kind::Single => Granularity::Character,
            mouse::click::Kind::Double => Granularity::Word,
            mouse::click::Kind::Triple => Granularity::Paragraph,
        };
        if self.granularity != Granularity::Character {
            let range = unit(self.granularity);
            let start = Position {
                byte: range.start,
                ..at
            };
            let end = Position {
                byte: range.end,
                ..at
            };
            self.anchor = Some(start);
            self.focus = Some(end);
            self.origin = Some((start, end));
        }
    }
    pub fn begin_motion(&mut self) {
        self.candidate = None;
    }
    pub fn finish_motion(&mut self) -> bool {
        if let Some(MotionCandidate {
            at,
            unit: (start, end),
            ..
        }) = self.candidate.take()
        {
            let previous = (self.anchor, self.focus);
            self.extend(at);
            if let Some((origin_start, origin_end)) = self.origin {
                if start < origin_start {
                    self.anchor = Some(origin_end);
                    self.focus = Some(start);
                } else {
                    self.anchor = Some(origin_start);
                    self.focus = Some(end.max(origin_end));
                }
            }
            let changed = previous != (self.anchor, self.focus);
            if changed {
                self.last_click = None;
            }
            changed
        } else {
            false
        }
    }
    fn extend(&mut self, at: Position) {
        self.focus = Some(at);
        self.moved |= self.pressed_at != Some(at);
    }
    fn local_range(&self, entry: usize, block: usize, bytes: Range<usize>) -> Range<usize> {
        let Some((a, b)) = self.range() else {
            return 0..0;
        };
        let start = Position {
            entry,
            block,
            byte: bytes.start,
        }
        .max(a);
        let end = Position {
            entry,
            block,
            byte: bytes.end,
        }
        .min(b);
        if start >= end {
            return 0..0;
        }
        start.byte - bytes.start..end.byte - bytes.start
    }
}

pub fn selection_motion(event: &Event) -> bool {
    matches!(
        event,
        Event::Mouse(
            mouse::Event::CursorMoved { .. } | mouse::Event::ButtonReleased(mouse::Button::Left)
        ) | Event::Window(iced::window::Event::RedrawRequested(_))
    )
}

#[derive(Clone)]
pub struct Block {
    pub text: String,
    pub separator: &'static str,
}

pub fn copy_blocks(
    selection: &Selection,
    entries: impl IntoIterator<Item = (usize, Vec<Block>)>,
) -> String {
    let Some((start, end)) = selection.range() else {
        return String::new();
    };
    let mut result = String::new();
    for (entry, blocks) in entries {
        for (block, content) in blocks.into_iter().enumerate() {
            let beginning = Position {
                entry,
                block,
                byte: 0,
            };
            if beginning > start && beginning <= end {
                result.push_str(content.separator);
            }
            let range = selection.local_range(entry, block, 0..content.text.len());
            result.push_str(&content.text[range]);
        }
    }
    result
}

pub struct Viewer<'a> {
    pub find: Paint,
    media: Option<(
        &'a crate::markdown_images::Cache,
        &'a crate::ui::audio::Player,
    )>,
    controls: Option<(&'a crate::equations::Cache, EntryCopy<'a>)>,
    fences: Option<&'a crate::code_highlight::Fences>,
    next_code: Cell<usize>,
    selection: Shared,
    entry: usize,
    next: Cell<usize>,
    collect_blocks: bool,
    pub blocks: RefCell<Vec<Block>>,
}
impl<'a> Viewer<'a> {
    pub fn new(selection: Shared, entry: usize) -> Self {
        Self {
            find: Paint::default(),
            media: None,
            controls: None,
            fences: None,
            next_code: Cell::new(0),
            selection,
            entry,
            next: Cell::new(0),
            collect_blocks: false,
            blocks: RefCell::new(Vec::new()),
        }
    }
    pub fn with_blocks(mut self) -> Self {
        self.collect_blocks = true;
        self
    }
    pub fn start_block(&self, block: usize) {
        self.next.set(block);
    }
    pub fn start_code(&self, code: usize) {
        self.next_code.set(code);
    }
    pub fn with_fences(mut self, fences: &'a crate::code_highlight::Fences) -> Self {
        self.fences = Some(fences);
        self
    }
    pub fn with_controls(
        mut self,
        equations: &'a crate::equations::Cache,
        entry: EntryCopy<'a>,
    ) -> Self {
        self.controls = Some((equations, entry));
        self
    }
    pub fn with_media(
        mut self,
        images: &'a crate::markdown_images::Cache,
        audio: &'a crate::ui::audio::Player,
    ) -> Self {
        self.media = Some((images, audio));
        self
    }
    fn block(
        &self,
        spans: Arc<[Span<'static, String>]>,
        size: Pixels,
        font: Font,
        separator: &'static str,
    ) -> Element<'static, Message> {
        let block = self.next.get();
        self.next.set(block + 1);
        if self.collect_blocks {
            self.blocks.borrow_mut().push(Block {
                text: spans.iter().map(|span| span.text.as_ref()).collect(),
                separator,
            });
        }
        selectable(
            spans,
            size,
            font,
            self.selection.clone(),
            Position {
                entry: self.entry,
                block,
                byte: 0,
            },
            SelectableText::Block,
            self.find.clone(),
        )
    }

    pub(crate) fn windowed_code(
        &self,
        settings: markdown::Settings,
        code: &'a str,
        lines: &[markdown::Text],
        range: Range<usize>,
        widths: &[usize],
        pitch: f32,
    ) -> Element<'a, Message> {
        let start = self.next.get();
        let mut mounted: Vec<_> = range.collect();
        mounted.extend_from_slice(widths);
        mounted.sort_unstable();
        mounted.dedup();
        let mut rows = Vec::with_capacity(mounted.len() + 2);
        let mut next = 0;
        for i in mounted {
            if next < i {
                rows.push((
                    (next, false),
                    iced::widget::space()
                        .height((i - next) as f32 * pitch)
                        .into(),
                ));
            }
            self.start_block(start + i);
            rows.push(((i, true), self.code_line(settings, &lines[i], i)));
            next = i + 1;
        }
        if next < lines.len() {
            rows.push((
                (next, false),
                iced::widget::space()
                    .height((lines.len() - next) as f32 * pitch)
                    .into(),
            ));
        }
        self.start_block(start + lines.len());
        self.code_frame(settings, code, crate::keyed_column::keyed_column(rows))
    }

    fn code_line(
        &self,
        settings: markdown::Settings,
        line: &markdown::Text,
        i: usize,
    ) -> Element<'static, Message> {
        let style = markdown::Style {
            font: settings.style.code_block_font,
            ..settings.style
        };
        self.block(
            self.fences
                .and_then(|f| f.line(self.next_code.get(), i))
                .unwrap_or_else(|| line.spans(style)),
            settings.code_size,
            settings.style.code_block_font,
            if i == 0 { "\n\n" } else { "\n" },
        )
    }
    fn part_menu(
        &self,
        content: Element<'a, Message>,
        part: Part,
        source: &'a str,
    ) -> Element<'a, Message> {
        let area: Element<'a, Message> = iced::widget::mouse_area(content)
            .on_right_press(Message::Press(Press::TextMenu(Target::Chat {
                entry: self.entry,
                selected: false,
                link: None,
                part: None,
            })))
            .into();
        area.map(move |mut message| {
            if let Message::Press(Press::TextMenu(Target::Chat { part: target, .. })) = &mut message
            {
                *target = Some((part, Arc::from(source)));
            }
            message
        })
    }

    fn code_frame(
        &self,
        settings: markdown::Settings,
        code: &'a str,
        body: Element<'a, Message>,
    ) -> Element<'a, Message> {
        const COPY_SIZE: f32 = 24.;
        let size = settings.code_size;
        let inset = iced::Padding::new(size.0 / 4.);
        let frame = container(horizontal(container(body).padding(size)))
            .width(Length::Fill)
            .padding(inset.right(inset.right + COPY_SIZE))
            .style(theme::code_block);
        let index = self.next_code.get();
        self.next_code.set(index + 1);
        let Some((_, entry)) = self.controls else {
            return frame.into();
        };
        let copy = entry.button(Part::Code(index), code, |icon| {
            theme::button(container(icon.view(16.)).center(COPY_SIZE)).padding(0)
        });
        self.part_menu(
            hover(
                frame,
                container(copy).align_right(Length::Fill).padding(inset),
            ),
            Part::Code(index),
            code,
        )
    }
}

impl<'a> markdown::Viewer<'a, Message> for Viewer<'a> {
    fn on_link_click(url: String) -> Message {
        Message::Link(url)
    }
    fn paragraph(
        &self,
        settings: markdown::Settings,
        text: &markdown::Text,
    ) -> Element<'a, Message> {
        self.block(
            text.spans(settings.style),
            settings.text_size,
            Font::DEFAULT,
            "\n\n",
        )
    }
    fn display_math(&self, settings: markdown::Settings, source: &'a str) -> Element<'a, Message> {
        let block = self.next.get();
        let literal = self.block(
            Arc::from([Span::new(source.to_owned())]),
            settings.text_size,
            Font::MONOSPACE,
            "\n\n",
        );
        let Some((cache, entry)) = self.controls else {
            return literal;
        };
        let equation = if self.find.block(block).is_empty() {
            cache.view(entry, block, source, settings.text_size, literal)
        } else {
            literal
        };
        self.part_menu(equation, Part::Equation(block), source)
    }
    fn heading(
        &self,
        settings: markdown::Settings,
        level: &'a markdown::HeadingLevel,
        text: &'a markdown::Text,
        index: usize,
    ) -> Element<'a, Message> {
        use markdown::HeadingLevel::*;
        let size = match level {
            H1 => settings.h1_size,
            H2 => settings.h2_size,
            H3 => settings.h3_size,
            H4 => settings.h4_size,
            H5 => settings.h5_size,
            H6 => settings.h6_size,
        };
        container(self.block(text.spans(settings.style), size, Font::DEFAULT, "\n\n"))
            .padding(iced::Padding::default().top(if index > 0 {
                settings.text_size.0 / 2.
            } else {
                0.
            }))
            .into()
    }
    fn code_block(
        &self,
        settings: markdown::Settings,
        _language: Option<&'a str>,
        code: &'a str,
        lines: &'a [markdown::Text],
    ) -> Element<'a, Message> {
        self.code_frame(
            settings,
            code,
            column(
                lines
                    .iter()
                    .enumerate()
                    .map(|(i, line)| self.code_line(settings, line, i)),
            )
            .into(),
        )
    }
    fn image(
        &self,
        settings: markdown::Settings,
        url: &'a String,
        title: &'a str,
        alt: &markdown::Text,
    ) -> Element<'a, Message> {
        let caption = self.block(
            alt.spans(settings.style),
            settings.text_size,
            Font::DEFAULT,
            "\n\n",
        );
        let mut body = column![].spacing(4);
        if let Some((images, audio)) = self.media {
            body = body.push(match images.audio.get(url) {
                Some(path) => audio.view(path),
                None => images.view(url),
            });
        }
        body = body.push(caption);
        let content = container(body)
            .max_width(640)
            .padding(iced::Padding::new(settings.spacing.0).bottom(0.));
        if title.is_empty() {
            content.into()
        } else {
            iced::widget::tooltip(
                content,
                iced::widget::text(title.to_owned()),
                iced::widget::tooltip::Position::FollowCursor,
            )
            .style(crate::theme::footer_surface)
            .into()
        }
    }
}

pub fn plain(
    value: &str,
    size: f32,
    color: Option<Color>,
    selection: Shared,
    at: Position,
) -> Element<'static, Message> {
    let mut span = Span::new(value.to_owned());
    span.color = color;
    selectable(
        Arc::from([span]),
        size.into(),
        Font::DEFAULT,
        selection,
        at,
        SelectableText::Plain,
        Paint::default(),
    )
}

fn prompt_spans(
    entry: &radar_core::store::Entry,
    bytes: Range<usize>,
    accent: Color,
) -> Arc<[Span<'static, String>]> {
    let literal = || Arc::from([Span::new(entry.text[bytes.clone()].to_owned())]);
    let radar_core::store::EntryKind::User { skill_links, .. } = &entry.kind else {
        return literal();
    };
    if skill_links.is_empty() {
        return literal();
    }
    let mut spans = Vec::new();
    let mut start = bytes.start;
    let first = skill_links.partition_point(|link| link.range.end <= start);
    for link in &skill_links[first..] {
        if link.range.start >= bytes.end {
            break;
        }
        let at = link.range.start.max(start);
        if start < at {
            spans.push(Span::new(entry.text[start..at].to_owned()));
        }
        start = link.range.end.min(bytes.end);
        spans.push(Span::new(entry.text[at..start].to_owned()).color(accent));
    }
    if start < bytes.end || spans.is_empty() {
        spans.push(Span::new(entry.text[start..bytes.end].to_owned()));
    }
    spans.into()
}

pub fn prompt_find(
    source: &radar_core::store::Entry,
    accent: Color,
    size: f32,
    selection: Shared,
    entry: usize,
    find: Paint,
) -> Element<'static, Message> {
    selectable(
        prompt_spans(source, 0..source.text.len(), accent),
        size.into(),
        Font::DEFAULT,
        selection,
        Position {
            entry,
            block: 0,
            byte: 0,
        },
        SelectableText::Plain,
        find,
    )
}

pub struct PromptText {
    source: Arc<radar_core::store::Entry>,
    units: std::cell::OnceCell<TextUnits>,
}
impl PromptText {
    pub fn new(source: Arc<radar_core::store::Entry>) -> Self {
        Self {
            source,
            units: Default::default(),
        }
    }
    pub fn entry(&self) -> &radar_core::store::Entry {
        &self.source
    }

    pub fn chunk(
        self: &Rc<Self>,
        bytes: Range<usize>,
        entry: usize,
        (size, accent): (f32, Color),
        width: Length,
        selection: Shared,
        find: Paint,
    ) -> Element<'static, Message> {
        let at = Position {
            entry,
            block: 0,
            byte: bytes.start,
        };
        let line = self.source.text[bytes.clone()].trim_end_matches(hard_break);
        selectable(
            prompt_spans(&self.source, bytes.start..bytes.start + line.len(), accent),
            size.into(),
            Font::DEFAULT,
            selection,
            at,
            SelectableText::Prompt(self.clone(), width),
            find,
        )
    }
}

#[derive(Default)]
pub struct ToolText {
    pub display: String,
    units: Option<TextUnits>,
}
impl ToolText {
    pub fn invalidate_units(&mut self) {
        self.units = None;
    }
    fn range(&mut self, byte: usize, granularity: Granularity) -> Range<usize> {
        let display = &self.display;
        self.units
            .get_or_insert_with(|| TextUnits::lines(display))
            .range(byte, granularity)
    }
}

pub fn tool_row(
    value: &str,
    selection: Shared,
    at: Position,
    height: f32,
    heading: bool,
    units: Rc<RefCell<ToolText>>,
) -> Element<'static, Message> {
    let span = Span::new(value.to_owned());
    let row = selectable(
        Arc::from([span]),
        12.into(),
        if heading {
            Font {
                weight: iced::font::Weight::Semibold,
                ..Font::DEFAULT
            }
        } else {
            Font::MONOSPACE
        },
        selection,
        at,
        SelectableText::Row { height, units },
        Paint::default(),
    );
    if heading {
        container(row)
            .style(|t| container::Style::default().color(crate::theme::colors(t).muted))
            .into()
    } else {
        row
    }
}

enum SelectableText {
    Block,
    Plain,
    Prompt(Rc<PromptText>, Length),
    Row {
        height: f32,
        units: Rc<RefCell<ToolText>>,
    },
}

fn selectable(
    spans: Arc<[Span<'static, String>]>,
    size: Pixels,
    font: Font,
    selection: Shared,
    at: Position,
    kind: SelectableText,
    find: Paint,
) -> Element<'static, Message> {
    let row_height = match &kind {
        SelectableText::Row { height, .. } => Some(*height),
        _ => None,
    };
    let line_height = row_height
        .map(|h| text::LineHeight::Absolute(h.into()))
        .unwrap_or_default();
    let wrapping = match &kind {
        SelectableText::Row { .. } | SelectableText::Prompt(_, Length::Shrink) => {
            text::Wrapping::None
        }
        _ => text::Wrapping::WordOrGlyph,
    };
    Element::new(Selectable {
        find,
        height: row_height.map_or(Length::Shrink, Length::Fixed),
        spans,
        kind,
        size,
        font,
        line_height,
        wrapping,
        selection,
        at,
    })
}

struct Selectable {
    find: Paint,
    height: Length,
    spans: Arc<[Span<'static, String>]>,
    kind: SelectableText,
    size: Pixels,
    font: Font,
    line_height: text::LineHeight,
    wrapping: text::Wrapping,
    selection: Shared,
    at: Position,
}
#[derive(Default)]
struct State {
    paragraph: Paragraph,
    spans: Arc<[Span<'static, String>]>,
    index: TextIndex,
    decorations: Vec<(usize, Vec<Rectangle>)>,
    content: String,
    units: Option<Arc<TextUnits>>,
    units_key: Option<(usize, Paragraphs)>,
    pressed_link: Option<String>,
}

fn decoration_bounds(
    paragraph: &Paragraph,
    span_count: usize,
    decorated: impl Iterator<Item = usize>,
) -> Vec<(usize, Vec<Rectangle>)> {
    let mut result: Vec<_> = decorated.map(|i| (i, Vec::<Rectangle>::new())).collect();
    if result.is_empty() {
        return result;
    }

    let mut slots: Vec<Option<usize>> = vec![None; span_count];
    for (slot, (index, _)) in result.iter().enumerate() {
        slots[*index] = Some(slot);
    }
    for run in paragraph.buffer().layout_runs() {
        for glyph in run.glyphs {
            let Some(slot) = slots.get(glyph.metadata).copied().flatten() else {
                continue;
            };
            let regions = &mut result[slot].1;
            let y = run.line_top + glyph.y;
            let height = glyph.line_height_opt.unwrap_or(run.line_height);
            if let Some(last) = regions.last_mut()
                && last.y == y
                && (last.x + last.width - glyph.x).abs() < 0.5
            {
                last.width += glyph.w;
            } else {
                regions.push(Rectangle::new(
                    Point::new(glyph.x, y),
                    Size::new(glyph.w, height),
                ));
            }
        }
    }
    result
}

#[derive(Default)]
struct TextIndex {
    graphemes: Vec<usize>,
    lines: Vec<Range<usize>>,
}
impl TextIndex {
    fn new(content: &str, buffer: &cosmic_text::Buffer) -> Self {
        let graphemes = content
            .grapheme_indices(true)
            .map(|(byte, _)| byte)
            .chain([content.len()])
            .collect();
        let mut lines: Vec<_> = cosmic_text::BidiParagraphs::new(content)
            .map(|line| {
                let start = line.as_ptr() as usize - content.as_ptr() as usize;
                start..start + line.len()
            })
            .collect();
        if lines.is_empty() {
            lines.push(0..0);
        }
        debug_assert_eq!(lines.len(), buffer.lines.len());
        Self { graphemes, lines }
    }
    fn nearest(&self, byte: usize) -> usize {
        let mut index = self
            .graphemes
            .partition_point(|&boundary| boundary < byte)
            .min(self.graphemes.len() - 1);
        if index > 0
            && byte.abs_diff(self.graphemes[index - 1]) <= byte.abs_diff(self.graphemes[index])
        {
            index -= 1;
        }
        index
    }
    fn cursor(&self, byte: usize) -> cosmic_text::Cursor {
        let line = self.lines.partition_point(|range| range.start <= byte) - 1;
        let range = &self.lines[line];
        cosmic_text::Cursor::new(line, byte.min(range.end) - range.start)
    }
}
struct Hit {
    byte: usize,
    unit_byte: usize,
}
impl Selectable {
    fn unit(&self, state: &mut State, byte: usize, granularity: Granularity) -> Range<usize> {
        if granularity == Granularity::Character {
            return byte..byte;
        }
        match &self.kind {
            SelectableText::Prompt(text, _) => text
                .units
                .get_or_init(|| TextUnits::new(&text.source.text, 0, Paragraphs::BlankLines))
                .range(byte, granularity),
            SelectableText::Row { units, .. } => units.borrow_mut().range(byte, granularity),
            SelectableText::Block | SelectableText::Plain => {
                let paragraphs = match self.kind {
                    SelectableText::Block => Paragraphs::Block,
                    _ => Paragraphs::BlankLines,
                };
                let key = (self.at.byte, paragraphs);
                if state.units_key != Some(key) || state.units.is_none() {
                    state.units = Some(Arc::new(TextUnits::new(
                        &state.content,
                        self.at.byte,
                        paragraphs,
                    )));
                    state.units_key = Some(key);
                }
                state
                    .units
                    .as_ref()
                    .expect("initialized text units")
                    .range(byte, granularity)
            }
        }
    }
    fn hit(&self, state: &State, point: Point) -> Option<Hit> {
        let buffer = state.paragraph.buffer();
        let hit = buffer.hit(point.x, point.y)?;
        let offset = state.index.lines[hit.line].start;
        let boundary = state.index.nearest(offset + hit.index);
        let byte = state.index.graphemes[boundary];
        let unit_byte = if hit.affinity == cosmic_text::Affinity::Before && byte > offset {
            state.index.graphemes[boundary - 1]
        } else {
            byte
        };
        Some(Hit { byte, unit_byte })
    }
    fn highlight(&self, state: &State) -> Option<impl Iterator<Item = Rectangle>> {
        let range = self.selection.borrow().local_range(
            self.at.entry,
            self.at.block,
            self.at.byte..self.at.byte + state.content.len(),
        );
        if range.is_empty() {
            return None;
        }
        let start = state.index.cursor(range.start);
        let end = state.index.cursor(range.end);
        Some(
            state
                .paragraph
                .buffer()
                .layout_runs()
                .filter_map(move |run| {
                    let (x, width) = run.highlight(start, end)?;
                    Some(Rectangle {
                        x,
                        y: run.line_top,
                        width,
                        height: run.line_height,
                    })
                }),
        )
    }
    fn link(&self, state: &State, point: Point) -> Option<String> {
        state
            .paragraph
            .hit_span(point)
            .and_then(|i| self.spans[i].link.clone())
    }
}
impl Widget<Message, iced::Theme, iced::Renderer> for Selectable {
    fn tag(&self) -> tree::Tag {
        tree::Tag::of::<State>()
    }
    fn state(&self) -> tree::State {
        tree::State::new(State::default())
    }
    fn operate(
        &mut self,
        tree: &mut Tree,
        layout: Layout<'_>,
        _renderer: &iced::Renderer,
        operation: &mut dyn Operation,
    ) {
        operation.text(
            None,
            layout.bounds(),
            &tree.state.downcast_ref::<State>().content,
        );
    }
    fn size(&self) -> Size<Length> {
        let width = if let SelectableText::Prompt(_, width) = self.kind {
            width
        } else {
            Length::Shrink
        };
        Size::new(width, self.height)
    }
    fn layout(
        &mut self,
        tree: &mut Tree,
        _renderer: &iced::Renderer,
        limits: &layout::Limits,
    ) -> layout::Node {
        layout::sized(limits, self.size().width, self.height, |limits| {
            let state = tree.state.downcast_mut::<State>();
            let spans_replaced = !Arc::ptr_eq(&state.spans, &self.spans);
            let spans_changed = spans_replaced && state.spans != self.spans;
            if spans_changed {
                let content: String = self.spans.iter().map(|span| span.text.as_ref()).collect();
                if content != state.content {
                    state.content = content;
                    state.units = None;
                    state.units_key = None;
                }
            }
            let text = iced::advanced::Text {
                content: self.spans.as_ref(),
                bounds: limits.max(),
                size: self.size,
                font: self.font,
                line_height: self.line_height,
                align_x: text::Alignment::Default,
                align_y: iced::alignment::Vertical::Top,
                shaping: text::Shaping::Advanced,
                wrapping: self.wrapping,
            };
            let geometry_changed = if spans_changed
                || state.paragraph.compare(text.with_content(())) == text::Difference::Shape
            {
                state.paragraph = Paragraph::with_spans(text);
                state.index = TextIndex::new(&state.content, state.paragraph.buffer());
                true
            } else if state.paragraph.bounds() != text.bounds {
                state.paragraph.resize(text.bounds);
                true
            } else {
                false
            };
            let decorated_spans = || {
                self.spans.iter().enumerate().filter_map(|(index, span)| {
                    (span.highlight.is_some() || span.underline || span.strikethrough)
                        .then_some(index)
                })
            };
            if geometry_changed
                || (spans_replaced
                    && !decorated_spans().eq(state.decorations.iter().map(|(index, _)| *index)))
            {
                state.decorations =
                    decoration_bounds(&state.paragraph, self.spans.len(), decorated_spans());
            }
            if spans_replaced {
                state.spans = self.spans.clone();
            }
            state.paragraph.min_bounds()
        })
    }
    fn update(
        &mut self,
        tree: &mut Tree,
        event: &Event,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        _renderer: &iced::Renderer,
        _clipboard: &mut dyn Clipboard,
        shell: &mut Shell<'_, Message>,
        viewport: &Rectangle,
    ) {
        let state = tree.state.downcast_mut::<State>();
        let bounds = layout.bounds();
        let position = cursor
            .position()
            .filter(|p| viewport.contains(*p) && bounds.contains(*p))
            .map(|p| p - bounds.position());
        if let Event::Window(iced::window::Event::RedrawRequested(_)) = event
            && let Some(frame) = &self.find.frame
        {
            let chat = frame.viewport.get();
            if bounds.y + bounds.height > chat.y && bounds.y < chat.y + chat.height {
                let start = Position {
                    byte: self.at.byte
                        + if bounds.y >= chat.y {
                            0
                        } else {
                            self.hit(state, Point::new(0., chat.y - bounds.y))
                                .map_or(0, |hit| hit.byte)
                        },
                    ..self.at
                };
                let end = Position {
                    byte: self.at.byte
                        + if bounds.y + bounds.height <= chat.y + chat.height {
                            state.content.len()
                        } else {
                            self.hit(
                                state,
                                Point::new(bounds.width, chat.y + chat.height - bounds.y),
                            )
                            .map_or(state.content.len(), |hit| hit.byte)
                        },
                    ..self.at
                };
                frame.include(start, end);
            }
            if let Some(token) = self.find.reveal
                && let Some(hit) = self.find.active.filter(|h| h.block == self.at.block)
            {
                let target = state
                    .paragraph
                    .buffer()
                    .layout_runs()
                    .find_map(|run| {
                        let line = self.at.byte + state.index.lines[run.line_i].start;
                        let mut glyphs = run
                            .glyphs
                            .iter()
                            .filter(|g| line + g.end > hit.start && line + g.start < hit.end);
                        let g = glyphs.next()?;
                        let (left, right) = glyphs
                            .fold((g.x, g.x + g.w), |(l, r), g| (l.min(g.x), r.max(g.x + g.w)));
                        Some(Rectangle {
                            x: bounds.x + left,
                            y: bounds.y + run.line_top,
                            width: right - left,
                            height: run.line_height,
                        })
                    })
                    .unwrap_or(bounds);
                let geometry = Some((token, target, chat, *viewport));
                if frame.located.replace(geometry) != geometry {
                    shell.publish(Message::Find(crate::ui::find::Action::Located {
                        token,
                        target,
                        chat,
                        inner: *viewport,
                    }));
                }
            }
        }
        if self.selection.borrow().dragging
            && selection_motion(event)
            && let Some(p) = cursor.position().filter(|p| viewport.contains(*p))
        {
            let x = p.x.clamp(bounds.x, bounds.x + bounds.width);
            let y = p.y.clamp(bounds.y, bounds.y + bounds.height);
            let distance = (p.x - x).powi(2) + (p.y - y).powi(2);
            let mut selection = self.selection.borrow_mut();
            if selection
                .candidate
                .as_ref()
                .is_none_or(|best| distance < best.distance)
                && let Some(hit) = self.hit(state, Point::new(x - bounds.x, y - bounds.y))
            {
                let at = Position {
                    byte: self.at.byte + hit.byte,
                    ..self.at
                };
                let range = self.unit(state, self.at.byte + hit.unit_byte, selection.granularity);
                selection.candidate = Some(MotionCandidate {
                    at,
                    unit: (
                        Position {
                            byte: range.start,
                            ..at
                        },
                        Position {
                            byte: range.end,
                            ..at
                        },
                    ),
                    distance,
                });
            }
        }

        match event {
            Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Right)) => {
                if let Some(position) = position {
                    let point = Point::new(position.x, position.y);
                    let selected = self
                        .highlight(state)
                        .is_some_and(|mut regions| regions.any(|rect| rect.contains(point)));
                    shell.publish(Message::Press(Press::TextMenu(Target::Chat {
                        entry: self.at.entry,
                        selected,
                        link: self.link(state, point),
                        part: None,
                    })));
                    shell.capture_event();
                }
            }
            Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)) => {
                state.pressed_link = None;
                if let Some(point) = position
                    && let Some(hit) = self.hit(state, Point::new(point.x, point.y))
                {
                    self.selection.borrow_mut().press(
                        Position {
                            byte: self.at.byte + hit.byte,
                            ..self.at
                        },
                        cursor.position().expect("hit has a cursor"),
                        |g| self.unit(state, self.at.byte + hit.unit_byte, g),
                    );
                    state.pressed_link = self.link(state, Point::new(point.x, point.y));
                    shell.capture_event();
                    shell.request_redraw();
                }
            }
            Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)) => {
                if let Some(link) = state.pressed_link.take()
                    && !self.selection.borrow().moved
                    && position.is_some_and(|p| {
                        let point = Point::new(p.x, p.y);
                        self.link(state, point).as_ref() == Some(&link)
                            && self.hit(state, point).is_some_and(|hit| {
                                self.selection.borrow().pressed_at
                                    == Some(Position {
                                        byte: self.at.byte + hit.byte,
                                        ..self.at
                                    })
                            })
                    })
                {
                    shell.publish(Message::Link(link));
                }
            }
            _ => {}
        }
    }
    fn draw(
        &self,
        tree: &Tree,
        renderer: &mut iced::Renderer,
        theme: &iced::Theme,
        style: &renderer::Style,
        layout: Layout<'_>,
        _cursor: mouse::Cursor,
        viewport: &Rectangle,
    ) {
        let Some(clip) = layout.bounds().intersection(viewport) else {
            return;
        };
        let state = tree.state.downcast_ref::<State>();
        let paragraph = &state.paragraph;
        let translation = layout.position() - Point::ORIGIN;
        for (index, regions) in &state.decorations {
            let span = &self.spans[*index];
            if let Some(highlight) = span.highlight {
                for bounds in regions {
                    renderer.fill_quad(
                        renderer::Quad {
                            bounds: bounds.expand(span.padding) + translation,
                            border: highlight.border,
                            ..Default::default()
                        },
                        highlight.background,
                    );
                }
            }
            if span.underline || span.strikethrough {
                let size = span.size.unwrap_or(self.size);
                let line_height = span
                    .line_height
                    .unwrap_or(self.line_height)
                    .to_absolute(size);
                let color = span.color.unwrap_or(style.text_color);
                let baseline =
                    translation + Vector::new(0., size.0 + (line_height.0 - size.0) / 2.);
                for bounds in regions {
                    if span.underline {
                        renderer.fill_quad(
                            renderer::Quad {
                                bounds: Rectangle::new(
                                    bounds.position() + baseline - Vector::new(0., size.0 * 0.08),
                                    Size::new(bounds.width, 1.),
                                ),
                                ..Default::default()
                            },
                            color,
                        );
                    }
                    if span.strikethrough {
                        renderer.fill_quad(
                            renderer::Quad {
                                bounds: Rectangle::new(
                                    bounds.position() + baseline - Vector::new(0., size.0 / 2.),
                                    Size::new(bounds.width, 1.),
                                ),
                                ..Default::default()
                            },
                            color,
                        );
                    }
                }
            }
        }
        let hits = self.find.block(self.at.block);
        if !hits.is_empty() {
            let colors = crate::theme::colors(theme);
            renderer.with_layer(clip, |renderer| {
                for run in paragraph.buffer().layout_runs() {
                    let y = layout.position().y + run.line_top;
                    if y + run.line_height <= clip.y {
                        continue;
                    }
                    if y >= clip.y + clip.height {
                        break;
                    }
                    let line = self.at.byte + state.index.lines[run.line_i].start;
                    let mut area: Option<(bool, Rectangle)> = None;
                    let mut fill = |(active, bounds)| {
                        renderer.fill_quad(
                            renderer::Quad {
                                bounds,
                                ..Default::default()
                            },
                            if active {
                                colors.warning.scale_alpha(0.8)
                            } else {
                                colors.accent.scale_alpha(0.32)
                            },
                        )
                    };
                    for g in run.glyphs {
                        let byte = line + g.start;
                        let i = hits.partition_point(|h| h.end <= byte);
                        if let Some(h) = hits.get(i).filter(|h| h.start < line + g.end) {
                            let active = self.find.active == Some(*h);
                            let x = layout.position().x + g.x;
                            if let Some((a, rect)) = &mut area
                                && *a == active
                                && (rect.x + rect.width - x).abs() < 0.5
                            {
                                rect.width = x + g.w - rect.x;
                            } else {
                                if let Some(prev) = area.take() {
                                    fill(prev)
                                }
                                area = Some((
                                    active,
                                    Rectangle {
                                        x,
                                        y,
                                        width: g.w,
                                        height: run.line_height,
                                    },
                                ));
                            }
                        } else if let Some(prev) = area.take() {
                            fill(prev)
                        }
                    }
                    if let Some(prev) = area {
                        fill(prev)
                    }
                }
            });
        }
        iced::widget::text::draw(
            renderer,
            style,
            layout.bounds(),
            paragraph,
            iced::widget::text::Style::default(),
            viewport,
        );
        if let Some(highlight) = self.highlight(state) {
            renderer.with_layer(clip, |renderer| {
                for rect in highlight {
                    renderer.fill_quad(
                        renderer::Quad {
                            bounds: rect + translation,
                            ..Default::default()
                        },
                        crate::theme::colors(theme).selection,
                    );
                }
            });
        }
    }
    fn mouse_interaction(
        &self,
        tree: &Tree,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
        _renderer: &iced::Renderer,
    ) -> mouse::Interaction {
        if let Some(p) = cursor
            .position()
            .filter(|p| viewport.contains(*p) && layout.bounds().contains(*p))
        {
            let point = p - layout.position();
            if self
                .link(
                    tree.state.downcast_ref::<State>(),
                    Point::new(point.x, point.y),
                )
                .is_some()
            {
                mouse::Interaction::Pointer
            } else {
                mouse::Interaction::Text
            }
        } else {
            mouse::Interaction::None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pointer_input::pointer_input;
    use iced::{
        advanced::clipboard,
        keyboard,
        widget::{column, scrollable, text_input},
    };
    use iced_runtime::{UserInterface, user_interface};

    fn renderer() -> iced::Renderer {
        crate::test_renderer::new(16.)
    }
    fn send(
        ui: &mut UserInterface<'_, Message, iced::Theme, iced::Renderer>,
        renderer: &mut iced::Renderer,
        event: Event,
        at: Point,
    ) -> Vec<Message> {
        let mut messages = vec![];
        ui.update(
            &[event],
            mouse::Cursor::Available(at),
            renderer,
            &mut clipboard::Null,
            &mut messages,
        );
        messages
    }
    fn press() -> Event {
        Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left))
    }
    fn release() -> Event {
        Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left))
    }
    fn motion(at: Point) -> Event {
        Event::Mouse(mouse::Event::CursorMoved { position: at })
    }
    fn key(key: keyboard::Key, code: keyboard::key::Code) -> Event {
        Event::Keyboard(keyboard::Event::KeyPressed {
            modified_key: key.clone(),
            key,
            physical_key: keyboard::key::Physical::Code(code),
            location: keyboard::Location::Standard,
            modifiers: keyboard::Modifiers::CTRL,
            text: None,
            repeat: false,
        })
    }

    #[derive(Default)]
    struct TextBounds(Vec<(String, Rectangle)>);
    impl Operation for TextBounds {
        fn traverse(&mut self, operate: &mut dyn FnMut(&mut dyn Operation)) {
            operate(self);
        }
        fn text(
            &mut self,
            _id: Option<&iced::advanced::widget::Id>,
            bounds: Rectangle,
            text: &str,
        ) {
            self.0.push((text.to_owned(), bounds));
        }
    }

    fn clicks(
        ui: &mut UserInterface<'_, Message, iced::Theme, iced::Renderer>,
        renderer: &mut iced::Renderer,
        at: Point,
        count: usize,
        hold: bool,
    ) {
        let events: Vec<_> = (0..count).flat_map(|_| [press(), release()]).collect();
        let mut messages = Vec::new();
        ui.update(
            &events[..events.len() - usize::from(hold)],
            mouse::Cursor::Available(at),
            renderer,
            &mut clipboard::Null,
            &mut messages,
        );
    }

    fn copied_text(selection: &Shared, text: &str) -> String {
        copy_blocks(
            &selection.borrow(),
            [(
                0,
                vec![Block {
                    text: text.into(),
                    separator: "",
                }],
            )],
        )
    }

    fn copied(selection: &Shared, viewer: &Viewer<'_>) -> String {
        copy_blocks(
            &selection.borrow(),
            [(viewer.entry, viewer.blocks.borrow().clone())],
        )
    }

    #[test]
    fn unbroken_progress_bar_reflows_inside_chat_width() {
        let progress = format!("[{}|] 1835/1835 100%", "=".repeat(158));
        let renderer = renderer();
        for kind in [SelectableText::Plain, SelectableText::Block] {
            let mut view = selectable(
                Arc::from([Span::new(progress.clone())]),
                Pixels(16.),
                Font::DEFAULT,
                Shared::default(),
                Position {
                    entry: 0,
                    block: 0,
                    byte: 0,
                },
                kind,
                Paint::default(),
            );
            let mut tree = Tree::new(view.as_widget());
            let mut previous_height = 0.;
            for width in [820., 320.] {
                let node = view.as_widget_mut().layout(
                    &mut tree,
                    &renderer,
                    &layout::Limits::new(Size::ZERO, Size::new(width, 1000.)),
                );
                let state = tree.state.downcast_ref::<State>();
                for run in state.paragraph.buffer().layout_runs() {
                    assert!(run.line_w <= width, "text overflows at width {width}");
                }
                assert!(node.size().height > previous_height);
                previous_height = node.size().height;
            }
        }
    }

    #[test]
    fn indexed_boundaries_follow_unicode_and_hard_lines_after_reflow_and_edits() {
        let mut renderer = renderer();
        let selection = Shared::default();
        let mut cache = user_interface::Cache::new();
        let original = "a\u{301}👩‍💻z\nsecond line with enough words to wrap\nlast";
        let mut heights = Vec::new();
        for (value, width) in [
            (original, 500.),
            (original, 90.),
            ("אבג\ncafé\nend", 300.),
            ("", 90.),
        ] {
            selection.borrow_mut().clear();
            let view = plain(
                value,
                16.,
                None,
                selection.clone(),
                Position {
                    entry: 0,
                    block: 0,
                    byte: 0,
                },
            );
            let mut ui = UserInterface::build(
                pointer_input(view, false, selection.clone()),
                Size::new(width, 1000.),
                cache,
                &mut renderer,
            );
            let mut bounds = TextBounds::default();
            ui.operate(&renderer, &mut bounds);
            let rect = bounds.0[0].1;
            heights.push(rect.height);

            let copy = || copied_text(&selection, value);

            if value.is_empty() {
                let at = Point::new(rect.x + 1., rect.y + 4.);
                send(&mut ui, &mut renderer, press(), at);
                send(&mut ui, &mut renderer, release(), at);
                assert!(selection.borrow().range().is_none());
            } else if value == original {
                let start = Point::new(rect.x + 1., rect.y + 4.);
                clicks(&mut ui, &mut renderer, start, 2, false);
                let (a, b) = selection.borrow().range().expect("word selection");
                assert!(value.is_char_boundary(a.byte) && value.is_char_boundary(b.byte));
                assert!(copy().starts_with("a\u{301}"));

                selection.borrow_mut().clear();
                let end = Point::new(rect.x + rect.width, rect.y + rect.height - 4.);
                send(
                    &mut ui,
                    &mut renderer,
                    press(),
                    Point::new(rect.x, rect.y + 4.),
                );
                send(&mut ui, &mut renderer, motion(end), end);
                send(&mut ui, &mut renderer, release(), end);
                assert_eq!(copy(), value);
            } else {
                clicks(
                    &mut ui,
                    &mut renderer,
                    Point::new(rect.x + 1., rect.y + 8.),
                    2,
                    false,
                );
                assert_eq!(copy(), "אבג");

                selection.borrow_mut().clear();
                let line2 = Point::new(rect.x, rect.y + 30.);
                let end = Point::new(rect.x + rect.width, rect.y + rect.height - 4.);
                send(&mut ui, &mut renderer, press(), line2);
                send(&mut ui, &mut renderer, motion(end), end);
                send(&mut ui, &mut renderer, release(), end);
                assert_eq!(copy(), "café\nend");
            }

            selection.borrow_mut().start(Position {
                entry: 0,
                block: 0,
                byte: 0,
            });
            selection.borrow_mut().extend(Position {
                entry: 0,
                block: 0,
                byte: value.len(),
            });
            ui.draw(
                &mut renderer,
                &iced::Theme::Dark,
                &renderer::Style {
                    text_color: Color::WHITE,
                },
                mouse::Cursor::Unavailable,
            );
            cache = ui.into_cache();
        }
        assert!(
            heights[1] > heights[0],
            "narrowing must actually exercise visual reflow"
        );
    }

    #[test]
    fn selection_units_reuse_unchanged_text_and_refresh_text_offset_and_mode() {
        let mut renderer = renderer();
        let selection = Shared::default();
        let mut cache = user_interface::Cache::new();
        let original = "café cat\n\nlast";
        let edited = "ab cd cat\n\nlast";
        let block = Paragraphs::Block;
        let plain = Paragraphs::BlankLines;
        let white = Some(Color::WHITE);
        for (value, paragraphs, offset, width, color, word_end, paragraph_end) in [
            (original, block, 0, 500., None, 5, 15),
            (original, block, 0, 45., None, 5, 15),
            (original, block, 0, 45., white, 5, 15),
            (edited, block, 0, 500., None, 2, 15),
            (edited, block, 37, 500., None, 2, 15),
            (edited, plain, 37, 500., None, 2, 9),
            (edited, plain, 37, 90., None, 2, 9),
        ] {
            let mut span = Span::new(value.to_owned());
            span.color = color;
            let view = selectable(
                Arc::from([span]),
                16.into(),
                Font::DEFAULT,
                selection.clone(),
                Position {
                    entry: 3,
                    block: 2,
                    byte: offset,
                },
                match paragraphs {
                    Paragraphs::Block => SelectableText::Block,
                    _ => SelectableText::Plain,
                },
                Paint::default(),
            );
            let mut ui = UserInterface::build(
                pointer_input(view, false, selection.clone()),
                Size::new(width, 1000.),
                cache,
                &mut renderer,
            );
            let mut bounds = TextBounds::default();
            ui.operate(&renderer, &mut bounds);
            assert_eq!(
                bounds.0[0].0, value,
                "text operations must see the current retained text"
            );
            let point = bounds.0[0].1.position() + Vector::new(1., 8.);
            for (count, end) in [(2, word_end), (3, paragraph_end)] {
                selection.borrow_mut().clear();
                clicks(&mut ui, &mut renderer, point, count, false);
                let (start, finish) = selection
                    .borrow()
                    .range()
                    .expect("multi-click selects text");
                assert_eq!(
                    start,
                    Position {
                        entry: 3,
                        block: 2,
                        byte: offset
                    }
                );
                assert_eq!(
                    finish,
                    Position {
                        byte: offset + end,
                        ..start
                    }
                );
            }
            cache = ui.into_cache();
        }
    }

    #[test]
    fn retained_tool_rows_replace_shared_units_even_when_visible_text_is_unchanged() {
        let mut renderer = renderer();
        let selection = Shared::default();
        let mut cache = user_interface::Cache::new();
        for (source, end) in [
            ("prefix café tail", 17),
            ("prefix café much longer tail", 29),
        ] {
            let units = Rc::new(RefCell::new(ToolText {
                display: source.to_owned(),
                units: None,
            }));
            let mut ui = UserInterface::build(
                pointer_input(
                    tool_row(
                        "café",
                        selection.clone(),
                        Position {
                            entry: 0,
                            block: 0,
                            byte: 7,
                        },
                        20.,
                        false,
                        units,
                    ),
                    false,
                    selection.clone(),
                ),
                Size::new(300., 100.),
                cache,
                &mut renderer,
            );
            selection.borrow_mut().clear();
            clicks(&mut ui, &mut renderer, Point::new(1., 8.), 3, false);
            let (start, finish) = selection.borrow().range().unwrap();
            assert_eq!(start.byte, 0);
            assert_eq!(finish.byte, end);
            cache = ui.into_cache();
        }
    }

    #[test]
    fn units_follow_unicode_words_and_logical_not_visual_lines() {
        let text = "can't foo_bar café e\u{301} 👩‍💻  ...";
        let offset = 19;
        let units = TextUnits::new(text, offset, Paragraphs::Block);
        for expected in ["can't", "foo_bar", "café", "e\u{301}", "👩‍💻", "  ", "."] {
            let start = text.find(expected).unwrap();
            let range = units.range(offset + start, Granularity::Word);
            assert_eq!(&text[range.start - offset..range.end - offset], expected);
        }
        let text = "first\r\nstill first\r\n \t\r\nsecond\nline";
        let units = TextUnits::new(text, 0, Paragraphs::BlankLines);
        for (needle, expected) in [("still", "first\r\nstill first"), ("line", "second\nline")] {
            let range = units.range(text.find(needle).unwrap(), Granularity::Paragraph);
            assert_eq!(&text[range], expected);
        }
        let lines = TextUnits::lines(text);
        assert_eq!(
            &text[lines.range(text.find("still").unwrap(), Granularity::Paragraph)],
            "still first"
        );
    }

    #[test]
    fn double_click_uses_the_glyph_under_pointer_not_the_nearest_caret() {
        let selection = Shared::default();
        let mut renderer = renderer();
        let mut ui = UserInterface::build(
            pointer_input(
                selectable(
                    Arc::from([Span::new("a bc.".to_owned())]),
                    20.into(),
                    Font::MONOSPACE,
                    selection.clone(),
                    Position {
                        entry: 0,
                        block: 0,
                        byte: 0,
                    },
                    SelectableText::Block,
                    Paint::default(),
                ),
                false,
                selection.clone(),
            ),
            Size::new(300., 100.),
            user_interface::Cache::new(),
            &mut renderer,
        );
        let mut bounds = TextBounds::default();
        ui.operate(&renderer, &mut bounds);
        let bounds = bounds.0[0].1;
        let cell = bounds.width / 5.;
        for (x, expected) in [(0.8, "a"), (1.2, " "), (3.8, "bc"), (4.2, ".")] {
            selection.borrow_mut().clear();
            let at = Point::new(bounds.x + x * cell, bounds.center_y());
            clicks(&mut ui, &mut renderer, at, 2, false);
            assert_eq!(copied_text(&selection, "a bc."), expected);
        }
        selection.borrow_mut().clear();
        let at = Point::new(bounds.x + 2.49 * cell, bounds.center_y());
        let jitter = Point::new(bounds.x + 2.51 * cell, bounds.center_y());
        clicks(&mut ui, &mut renderer, at, 2, true);
        send(&mut ui, &mut renderer, motion(jitter), jitter);
        send(&mut ui, &mut renderer, release(), jitter);
        clicks(&mut ui, &mut renderer, jitter, 1, false);
        assert_eq!(copied_text(&selection, "a bc."), "a bc.");
        drop(ui);
        let text = "אבג דהו";
        let mut ui = UserInterface::build(
            pointer_input(
                plain(
                    text,
                    20.,
                    None,
                    selection.clone(),
                    Position {
                        entry: 0,
                        block: 0,
                        byte: 0,
                    },
                ),
                false,
                selection.clone(),
            ),
            Size::new(300., 100.),
            user_interface::Cache::new(),
            &mut renderer,
        );
        let mut bounds = TextBounds::default();
        ui.operate(&renderer, &mut bounds);
        let bounds = bounds.0[0].1;
        for (x, expected) in [
            (bounds.x + 0.1, "דהו"),
            (bounds.x + bounds.width - 0.1, "אבג"),
        ] {
            selection.borrow_mut().clear();
            clicks(
                &mut ui,
                &mut renderer,
                Point::new(x, bounds.center_y()),
                2,
                false,
            );
            assert_eq!(copied_text(&selection, text), expected);
        }
    }

    #[test]
    fn multiclick_markdown_drag_reverses_by_units_and_resets_after_other_interactions() {
        let selection = Shared::default();
        let content = markdown::Content::parse(
            "Before\n\nca**fé** with words that wrap onto another row.  \nHard break.\n\nAfter\n\n```text\ncode first\ncode second\n```\n",
        );
        let viewer = Viewer::new(selection.clone(), 0).with_blocks();
        let mut renderer = renderer();
        let mut ui = UserInterface::build(
            pointer_input(
                markdown::view_with(
                    content.items(),
                    markdown::Settings::from(iced::Theme::Dark),
                    &viewer,
                ),
                false,
                selection.clone(),
            ),
            Size::new(210., 600.),
            user_interface::Cache::new(),
            &mut renderer,
        );
        let mut bounds = TextBounds::default();
        ui.operate(&renderer, &mut bounds);
        let point = |prefix: &str| {
            let bounds = bounds
                .0
                .iter()
                .find(|(text, _)| text.starts_with(prefix))
                .unwrap()
                .1;
            Point::new(bounds.x + 1., bounds.y + 5.)
        };
        let at = point("café");
        let paragraph = "café with words that wrap onto another row.\nHard break.";
        clicks(&mut ui, &mut renderer, at, 2, true);
        assert_eq!(copied(&selection, &viewer), "café");
        for (target, expected) in [
            ("Before", "Before\n\ncafé"),
            (
                "After",
                "café with words that wrap onto another row.\nHard break.\n\nAfter",
            ),
            ("café", "café"),
        ] {
            let end = point(target);
            send(&mut ui, &mut renderer, motion(end), end);
            assert_eq!(copied(&selection, &viewer), expected);
        }
        send(&mut ui, &mut renderer, release(), at);
        clicks(&mut ui, &mut renderer, at, 1, false);
        assert!(selection.borrow().range().is_none());
        selection.borrow_mut().clear();
        clicks(&mut ui, &mut renderer, at, 3, true);
        assert_eq!(copied(&selection, &viewer), paragraph);
        for (target, expected) in [
            ("Before", format!("Before\n\n{paragraph}")),
            ("After", format!("{paragraph}\n\nAfter")),
            ("café", paragraph.to_owned()),
        ] {
            let end = point(target);
            send(&mut ui, &mut renderer, motion(end), end);
            assert_eq!(copied(&selection, &viewer), expected);
        }
        send(&mut ui, &mut renderer, release(), at);
        assert_eq!(copied(&selection, &viewer), paragraph);
        let messages = send(
            &mut ui,
            &mut renderer,
            key(
                keyboard::Key::Character("c".into()),
                keyboard::key::Code::KeyC,
            ),
            at,
        );
        assert!(matches!(messages.as_slice(), [Message::CopySelection]));
        clicks(&mut ui, &mut renderer, Point::new(205., 590.), 1, false);
        clicks(&mut ui, &mut renderer, at, 1, false);
        assert!(selection.borrow().range().is_none());
        selection.borrow_mut().invalidate_entry(0);
        clicks(&mut ui, &mut renderer, at, 1, false);
        assert!(selection.borrow().range().is_none());
        selection.borrow_mut().clear();
        clicks(&mut ui, &mut renderer, point("code second"), 3, false);
        assert_eq!(copied(&selection, &viewer), "code second");
    }

    fn tool_ui<'a>(
        output: &'a crate::tool_output::Output,
        selection: &Shared,
        width: f32,
        cache: user_interface::Cache,
        renderer: &mut iced::Renderer,
    ) -> UserInterface<'a, Message, iced::Theme, iced::Renderer> {
        UserInterface::build(
            pointer_input(
                output.view("tool", selection.clone(), 0),
                false,
                selection.clone(),
            ),
            Size::new(width, 340.),
            cache,
            renderer,
        )
    }

    #[derive(Default)]
    struct ScrolledText {
        translation: iced::Vector,
        rows: Vec<(String, Rectangle)>,
    }
    impl Operation for ScrolledText {
        fn traverse(&mut self, visit: &mut dyn FnMut(&mut dyn Operation)) {
            visit(self);
        }
        fn scrollable(
            &mut self,
            _: Option<&iced::advanced::widget::Id>,
            _: Rectangle,
            _: Rectangle,
            translation: iced::Vector,
            _: &mut dyn iced::advanced::widget::operation::Scrollable,
        ) {
            self.translation = translation;
        }
        fn text(
            &mut self,
            _: Option<&iced::advanced::widget::Id>,
            mut bounds: Rectangle,
            text: &str,
        ) {
            bounds.x -= self.translation.x;
            bounds.y -= self.translation.y;
            self.rows.push((text.to_owned(), bounds));
        }
    }

    #[test]
    fn tool_multiclick_selects_unmounted_word_and_logical_line_across_reflow() {
        let selection = Shared::default();
        let word = "éclair".repeat(500);
        let line = format!("prefix {word} suffix");
        let source = format!("{line}\r\nshort\nlast");
        let mut output = crate::tool_output::Output::new("test", "cmd", &source, false);
        let display = crate::tool_output::display("test", "cmd", &source, false);
        let mut renderer = renderer();
        output.update(crate::tool_output::Event::Resize(320.));
        let mut ui = tool_ui(
            &output,
            &selection,
            320.,
            user_interface::Cache::new(),
            &mut renderer,
        );
        let mut bounds = TextBounds::default();
        ui.operate(&renderer, &mut bounds);
        let (row, bounds) = bounds
            .0
            .iter()
            .find(|(text, _)| text.starts_with("prefix "))
            .unwrap();
        assert!(row.len() < word.len());
        let at = Point::new(
            bounds.x + bounds.width * 9. / row.chars().count() as f32,
            bounds.center_y(),
        );
        let copy = || copied_text(&selection, &display);
        clicks(&mut ui, &mut renderer, at, 2, false);
        assert_eq!(copy(), word);
        selection.borrow_mut().clear();
        clicks(&mut ui, &mut renderer, at, 3, false);
        assert_eq!(copy(), line);
        let cache = ui.into_cache();
        output.update(crate::tool_output::Event::Resize(150.));
        let mut ui = tool_ui(&output, &selection, 150., cache, &mut renderer);
        let events = send(
            &mut ui,
            &mut renderer,
            Event::Mouse(mouse::Event::WheelScrolled {
                delta: mouse::ScrollDelta::Pixels { x: 0., y: -10000. },
            }),
            Point::new(20., 25.),
        );
        let cache = ui.into_cache();
        for message in events {
            if let Message::ToolOutput(_, event) = message {
                output.update(event);
            }
        }
        let mut ui = tool_ui(&output, &selection, 150., cache, &mut renderer);
        let mut painted = ScrolledText::default();
        ui.operate(&renderer, &mut painted);
        assert_eq!(copy(), line);
        let short = painted
            .rows
            .iter()
            .position(|(text, _)| text == "short")
            .unwrap_or_else(|| panic!("expected remounted rows: {:?}", painted.rows));
        for (index, expected) in [(short - 1, line.as_str()), (short, "short")] {
            let at = painted.rows[index].1.center();
            selection.borrow_mut().clear();
            clicks(&mut ui, &mut renderer, at, 3, false);
            assert_eq!(copy(), expected);
        }
    }

    #[test]
    fn batched_bounds_match_iced_for_bidi_wrapping_and_empty_spans() {
        let spans: [Span<'_, String>; 5] = [
            Span::new("LTR prefix אב"),
            Span::new("גד suffix "),
            Span::new(""),
            Span::new("wrapped words at a different size\nand after a hard break").size(23),
            Span::new(" plain tail"),
        ];
        for width in [96., 900.] {
            let paragraph = Paragraph::with_spans(iced::advanced::Text {
                content: &spans,
                bounds: Size::new(width, 1000.),
                size: 16.into(),
                font: Font::DEFAULT,
                line_height: text::LineHeight::default(),
                align_x: text::Alignment::Default,
                align_y: iced::alignment::Vertical::Top,
                shaping: text::Shaping::Advanced,
                wrapping: text::Wrapping::WordOrGlyph,
            });
            let decorated = [0, 1, 2, 3];
            let actual = decoration_bounds(&paragraph, spans.len(), decorated.into_iter());
            let iced_bounds: Vec<_> = decorated
                .iter()
                .map(|&i| (i, paragraph.span_bounds(i)))
                .collect();
            assert!(iced_bounds[2].1.is_empty());
            assert!(iced_bounds[3].1.len() >= 2);
            assert_eq!(actual[2], iced_bounds[2]);
            assert_eq!(actual[3], iced_bounds[3]);
            for idx in [0, 1] {
                assert_eq!(actual[idx].0, idx);
                assert_eq!(actual[idx].1.len(), 2);
                assert_eq!(actual[idx].1[0], iced_bounds[idx].1[0]);
            }
            let mut first_line: Vec<_> = actual[0].1.iter().chain(&actual[1].1).copied().collect();
            first_line.sort_by(|a, b| a.x.total_cmp(&b.x));
            assert_eq!(first_line[0].x, 0.0);
            for pair in first_line.windows(2) {
                assert!(((pair[0].x + pair[0].width) - pair[1].x).abs() < 0.01);
            }
        }
    }

    #[test]
    fn markdown_image_previews_preserve_alt_text_selection_positions() {
        let selection = Shared::default();
        let content = markdown::Content::parse("Before\n\n![Caption](image.png)\n\nAfter");
        let images = crate::markdown_images::Cache::default();
        let audio = crate::ui::audio::Player::default();
        let visible = Viewer::new(selection.clone(), 0)
            .with_media(&images, &audio)
            .with_blocks();
        let copy = Viewer::new(selection.clone(), 0).with_blocks();
        let settings = markdown::Settings::from(iced::Theme::Dark);
        let _ = markdown::view_with(content.items(), settings, &visible);
        let _ = markdown::view_with(content.items(), settings, &copy);
        for viewer in [visible, copy] {
            selection.borrow_mut().start(Position {
                entry: 0,
                block: 0,
                byte: 0,
            });
            selection.borrow_mut().extend(Position {
                entry: 0,
                block: 2,
                byte: 5,
            });
            assert_eq!(
                copy_blocks(&selection.borrow(), [(0, viewer.blocks.into_inner())]),
                "Before\n\nCaption\n\nAfter"
            );
        }
    }

    #[test]
    fn short_markdown_table_columns_share_the_full_chat_width() {
        let content = markdown::Content::parse("| ID | Status |\n| --- | --- |\n| 7 | Ready |");
        let viewer = Viewer::new(Shared::default(), 0);
        let view = markdown::view_with(
            content.items(),
            markdown::Settings::from(iced::Theme::Dark),
            &viewer,
        );
        let mut renderer = renderer();
        let mut ui = UserInterface::build(
            view,
            Size::new(600., 300.),
            user_interface::Cache::new(),
            &mut renderer,
        );
        let mut spacings = Vec::new();
        for width in [600., 1000.] {
            ui = ui.relayout(Size::new(width, 300.), &mut renderer);
            let mut cells = TextBounds::default();
            ui.operate(&renderer, &mut cells);
            assert_eq!(cells.0.len(), 4);
            let mut row_spacing = None;
            for [left, right] in cells.0.as_chunks::<2>().0 {
                assert!(
                    left.1.x + left.1.width <= right.1.x,
                    "columns must not overlap"
                );
                assert!(right.1.x + right.1.width <= width, "columns must not clip");
                row_spacing = Some(right.1.x - left.1.x);
            }
            spacings.push(row_spacing.unwrap());
        }
        assert!(
            spacings[1] > spacings[0],
            "columns should expand when the chat widens: {spacings:?}"
        );
    }

    #[test]
    fn markdown_table_reflows_before_resorting_to_horizontal_scroll() {
        let markdown = format!(
            "| Finding | Evidence |\n| --- | --- |\n| **{}** | `{}` |\n| Next | Row |",
            "Long formatted finding. ".repeat(10),
            "unbroken_identifier".repeat(8),
        );
        let content = markdown::Content::parse(&markdown);
        let viewer = Viewer::new(Shared::default(), 0);
        let view = markdown::view_with(
            content.items(),
            markdown::Settings::from(iced::Theme::Dark),
            &viewer,
        );
        let mut renderer = renderer();
        let mut ui = UserInterface::build(
            view,
            Size::new(840., 1000.),
            user_interface::Cache::new(),
            &mut renderer,
        );

        let mut wide = TextBounds::default();
        ui.operate(&renderer, &mut wide);
        ui = ui.relayout(Size::new(440., 1000.), &mut renderer);
        let mut narrow = TextBounds::default();
        ui.operate(&renderer, &mut narrow);
        for i in [2, 3] {
            let cell = narrow.0[i].1;
            assert!(cell.height > wide.0[i].1.height, "cell must rewrap");
            assert!(cell.x + cell.width <= 440.);
            assert!(cell.y + cell.height <= narrow.0[4].1.y);
        }

        ui = ui.relayout(Size::new(160., 1000.), &mut renderer);
        let mut squeezed = TextBounds::default();
        ui.operate(&renderer, &mut squeezed);
        let last = squeezed.0[3].1;
        assert!(last.x + last.width > 160.);
    }

    #[test]
    fn drag_across_markdown_and_messages_copies_visible_text_in_both_directions() {
        let selection = Shared::default();
        let content = markdown::Content::parse(
            "# Heading\n\nA **bold** café界.  \nHard break.\n\n```rust\nfirst\n\nlast\n```\n\n> Quoted\n\n| Left | Right |\n| --- | --- |\n| uno | dos |\n",
        );
        let viewer = Viewer::new(selection.clone(), 0).with_blocks();
        let md = markdown::view_with(
            content.items(),
            markdown::Settings::from(iced::Theme::Dark),
            &viewer,
        );
        let notice = "Final e\u{301}👩‍💻";
        let view = pointer_input(
            column![
                md,
                plain(
                    notice,
                    16.,
                    None,
                    selection.clone(),
                    Position {
                        entry: 1,
                        block: 0,
                        byte: 0
                    }
                ),
                text_input("", "composer").on_input(Message::Search)
            ]
            .spacing(12)
            .into(),
            false,
            selection.clone(),
        );
        let mut renderer = renderer();
        let mut ui = UserInterface::build(
            view,
            Size::new(400., 900.),
            user_interface::Cache::new(),
            &mut renderer,
        );
        let mut bounds = TextBounds::default();
        ui.operate(&renderer, &mut bounds);
        let heading = bounds
            .0
            .iter()
            .find(|(text, _)| text == "Heading")
            .unwrap()
            .1;
        let last = bounds.0.iter().find(|(text, _)| text == notice).unwrap().1;
        let first_point = Point::new(heading.x, heading.center_y());
        let last_point = Point::new(last.x + last.width - 0.1, last.center_y());
        for (start, end) in [(first_point, last_point), (last_point, first_point)] {
            send(&mut ui, &mut renderer, press(), start);
            send(&mut ui, &mut renderer, motion(end), end);
            send(&mut ui, &mut renderer, release(), end);
            assert!(!selection.borrow().dragging);
            ui.draw(
                &mut renderer,
                &iced::Theme::Dark,
                &renderer::Style {
                    text_color: Color::WHITE,
                },
                mouse::Cursor::Available(end),
            );
            send(
                &mut ui,
                &mut renderer,
                key(
                    keyboard::Key::Named(keyboard::key::Named::Control),
                    keyboard::key::Code::ControlLeft,
                ),
                end,
            );
            let messages = send(
                &mut ui,
                &mut renderer,
                key(
                    keyboard::Key::Character("c".into()),
                    keyboard::key::Code::KeyC,
                ),
                end,
            );
            assert!(
                matches!(messages.as_slice(), [Message::CopySelection]),
                "{messages:?}; range {:?}; start {start:?} end {end:?}",
                selection.borrow().range()
            );
            let blocks = viewer.blocks.borrow().clone();
            assert_eq!(
                copy_blocks(
                    &selection.borrow(),
                    [
                        (0, blocks),
                        (
                            1,
                            vec![Block {
                                text: notice.into(),
                                separator: "\n\n"
                            }]
                        )
                    ]
                ),
                "Heading\n\nA bold café界.\nHard break.\n\nfirst\n\nlast\n\nQuoted\n\nLeft\n\nRight\n\nuno\n\ndos\n\nFinal e\u{301}👩‍💻"
            );
        }
        send(
            &mut ui,
            &mut renderer,
            press(),
            Point::new(10., last.y + last.height + 20.),
        );
        assert!(selection.borrow().range().is_none());
    }

    #[test]
    fn link_clicks_work_but_link_drags_select_and_clip_to_the_viewport() {
        let selection = Shared::default();
        let content =
            markdown::Content::parse("[link words](https://example.com)\n\nsecond\n\nthird");
        let viewer = Viewer::new(selection.clone(), 0).with_blocks();
        let view = pointer_input(
            scrollable(markdown::view_with(
                content.items(),
                markdown::Settings::from(iced::Theme::Dark),
                &viewer,
            ))
            .height(45)
            .into(),
            false,
            selection.clone(),
        );
        let mut renderer = renderer();
        let mut ui = UserInterface::build(
            view,
            Size::new(300., 200.),
            user_interface::Cache::new(),
            &mut renderer,
        );
        let at = Point::new(4., 10.);
        send(&mut ui, &mut renderer, press(), at);
        assert!(
            matches!(send(&mut ui, &mut renderer, release(), at).as_slice(), [Message::Link(url)] if url == "https://example.com")
        );
        selection.borrow_mut().clear();
        send(&mut ui, &mut renderer, press(), at);
        let end = Point::new(60., 10.);
        send(&mut ui, &mut renderer, motion(end), end);
        assert!(send(&mut ui, &mut renderer, release(), end).is_empty());
        assert!(selection.borrow().range().is_some());
        let mut bounds = TextBounds::default();
        ui.operate(&renderer, &mut bounds);
        let clipped = bounds
            .0
            .iter()
            .find(|(text, _)| text == "third")
            .unwrap()
            .1
            .center();
        assert!(clipped.y > 45. && clipped.y < 200.);
        send(&mut ui, &mut renderer, press(), clipped);
        assert!(selection.borrow().anchor.is_none());
    }

    #[test]
    fn hard_line_hits_and_virtualized_rows_keep_source_offsets() {
        let mut renderer = renderer();
        for (sep, line_y) in [("\r\n", 50.), ("\u{85}", 30.), ("\u{2029}", 30.)] {
            let selection = Shared::default();
            let value = format!("alpha{sep}界{sep}");
            let view = pointer_input(
                plain(
                    &value,
                    16.,
                    None,
                    selection.clone(),
                    Position {
                        entry: 0,
                        block: 0,
                        byte: 0,
                    },
                ),
                false,
                selection.clone(),
            );
            let mut ui = UserInterface::build(
                view,
                Size::new(300., 200.),
                user_interface::Cache::new(),
                &mut renderer,
            );
            let start = Point::new(0., line_y);
            let end = Point::new(150., line_y);
            send(&mut ui, &mut renderer, press(), start);
            assert_eq!(
                selection.borrow().anchor.unwrap().byte,
                value.find('界').unwrap()
            );
            send(&mut ui, &mut renderer, motion(end), end);
            send(&mut ui, &mut renderer, release(), end);
            assert_eq!(copied_text(&selection, &value), "界");
            selection.borrow_mut().start(Position {
                entry: 0,
                block: 0,
                byte: 0,
            });
            selection.borrow_mut().extend(Position {
                entry: 0,
                block: 0,
                byte: value.len(),
            });
            ui.draw(
                &mut renderer,
                &iced::Theme::Dark,
                &renderer::Style {
                    text_color: Color::WHITE,
                },
                mouse::Cursor::Unavailable,
            );
        }
        let selection = Shared::default();
        let value = "αβ\nsecond 界\nthird";
        let view = pointer_input(
            plain(
                value,
                16.,
                None,
                selection.clone(),
                Position {
                    entry: 2,
                    block: 0,
                    byte: 0,
                },
            ),
            false,
            selection.clone(),
        );
        let mut ui = UserInterface::build(
            view,
            Size::new(200., 100.),
            user_interface::Cache::new(),
            &mut renderer,
        );
        send(&mut ui, &mut renderer, press(), Point::new(0., 30.));
        assert_eq!(selection.borrow().anchor.unwrap().byte, "αβ\n".len());
        drop(ui);
        let source = "Input\ncmd\n\nOutput\nrow one\nrow two 界\nlast";
        let offset = source.find("last").unwrap();
        let view = pointer_input(
            tool_row(
                "last",
                selection.clone(),
                Position {
                    entry: 5,
                    block: 0,
                    byte: offset,
                },
                17.,
                false,
                Rc::new(RefCell::new(ToolText {
                    display: source.to_owned(),
                    units: None,
                })),
            ),
            false,
            selection.clone(),
        );
        let mut ui = UserInterface::build(
            view,
            Size::new(200., 100.),
            user_interface::Cache::new(),
            &mut renderer,
        );
        send(
            &mut ui,
            &mut renderer,
            motion(Point::new(150., 8.)),
            Point::new(150., 8.),
        );
        send(&mut ui, &mut renderer, release(), Point::new(150., 8.));
        assert_eq!(
            copy_blocks(
                &selection.borrow(),
                [
                    (
                        2,
                        vec![Block {
                            text: value.into(),
                            separator: "\n\n"
                        }]
                    ),
                    (
                        3,
                        vec![Block {
                            text: "offscreen message".into(),
                            separator: "\n\n"
                        }]
                    ),
                    (
                        5,
                        vec![Block {
                            text: source.into(),
                            separator: "\n\n"
                        }]
                    )
                ]
            ),
            "second 界\nthird\n\noffscreen message\n\nInput\ncmd\n\nOutput\nrow one\nrow two 界\nlast"
        );
    }
    #[test]
    fn tool_whitespace_selection_draws_and_copies_original_line_endings_and_tabs() {
        let selection = Shared::default();
        let source = "α\r\nβ\t\t\tEND";
        let display = crate::tool_output::display("test", "cmd", source, false);
        let mut output = crate::tool_output::Output::new("test", "cmd", source, false);
        output.update(crate::tool_output::Event::Resize(160.));
        let mut renderer = renderer();
        let mut ui = tool_ui(
            &output,
            &selection,
            160.,
            user_interface::Cache::new(),
            &mut renderer,
        );
        let mut bounds = TextBounds::default();
        ui.operate(&renderer, &mut bounds);
        let end = bounds
            .0
            .iter()
            .find(|(text, _)| text.ends_with("END"))
            .unwrap()
            .1;
        send(
            &mut ui,
            &mut renderer,
            press(),
            Point::new(end.x + end.width - 0.1, end.center_y()),
        );
        assert_eq!(selection.borrow().anchor.unwrap().byte, display.len());
        let start = bounds.0.iter().find(|(text, _)| text == "α").unwrap().1;
        let at = Point::new(start.x, start.center_y());
        send(&mut ui, &mut renderer, motion(at), at);
        send(&mut ui, &mut renderer, release(), at);
        ui.draw(
            &mut renderer,
            &crate::theme::app(),
            &renderer::Style {
                text_color: Color::WHITE,
            },
            mouse::Cursor::Unavailable,
        );
        assert_eq!(copied_text(&selection, &display), source);
    }

    #[test]
    fn wheel_drag_rehits_virtual_tool_rows_without_pointer_motion() {
        for click_count in 1..=3 {
            let selection = Shared::default();
            let source: String = (0..120).map(|i| format!("line {i:03}\n")).collect();
            let mut output = crate::tool_output::Output::new("test", "cmd", &source, false);
            let mut renderer = renderer();
            let mut ui = tool_ui(
                &output,
                &selection,
                320.,
                user_interface::Cache::new(),
                &mut renderer,
            );
            let at = Point::new(0., 8.);
            clicks(&mut ui, &mut renderer, at, click_count, true);
            let messages = send(
                &mut ui,
                &mut renderer,
                Event::Mouse(mouse::Event::WheelScrolled {
                    delta: mouse::ScrollDelta::Pixels { x: 0., y: -680. },
                }),
                at,
            );
            let cache = ui.into_cache();
            for message in messages {
                if let Message::ToolOutput(_, event) = message {
                    output.update(event);
                }
            }
            let mut ui = tool_ui(&output, &selection, 320., cache, &mut renderer);
            send(
                &mut ui,
                &mut renderer,
                Event::Window(iced::window::Event::RedrawRequested(
                    iced::time::Instant::now(),
                )),
                at,
            );
            let display = crate::tool_output::display("test", "cmd", &source, false);
            let mut painted = ScrolledText::default();
            ui.operate(&renderer, &mut painted);
            let (row, _) = painted
                .rows
                .iter()
                .find(|(text, bounds)| text.starts_with("line ") && bounds.contains(at))
                .expect("scroll must expose a numbered source row under the stationary pointer");
            let expected_end = display.find(row.trim_end()).unwrap()
                + match click_count {
                    1 => 0,
                    2 => "line".len(),
                    3 => row.trim_end().len(),
                    _ => unreachable!(),
                };
            assert!(
                expected_end > selection.borrow().anchor.unwrap().byte,
                "scroll must advance the selection"
            );
            assert_eq!(selection.borrow().focus.unwrap().byte, expected_end);
            send(&mut ui, &mut renderer, release(), at);
            assert_eq!(copied_text(&selection, &display), &display[..expected_end]);
        }
    }
}
