use crate::{
    chat_selection::{self, Viewer},
    conversation_find::Paint,
    icons::Icon,
    keyed_column::keyed_column,
    theme,
    ui::Message,
    virtual_list::List,
};
use iced::{
    Element, Length, Padding,
    widget::{
        container,
        markdown::{self, Item},
        responsive, row, space, stack, text, tooltip,
    },
};
use std::{
    cell::{Cell, RefCell},
    collections::{BTreeMap, HashMap, HashSet},
    ops::Range,
    rc::Rc,
};

pub const PROMPT_PREVIEW_LINES: usize = 10;
const MIN_ITEMS: usize = 64;
const OVERSCAN: f32 = 160.;

pub fn visit_leaves(items: &[Item], f: &mut impl FnMut(&Item)) {
    for item in items {
        match item {
            Item::Quote(items) => visit_leaves(items, f),
            Item::List { bullets, .. } => {
                for bullet in bullets {
                    let (markdown::Bullet::Point { items } | markdown::Bullet::Task { items, .. }) =
                        bullet;
                    visit_leaves(items, f);
                }
            }
            Item::Table { columns, rows } => {
                for c in columns {
                    visit_leaves(&c.header, f);
                }
                for r in rows {
                    for cell in r.cells().iter().take(columns.len()) {
                        visit_leaves(cell, f);
                    }
                }
            }
            _ => f(item),
        }
    }
}

pub fn collect_text(
    items: &[Item],
    style: markdown::Style,
    range: Range<usize>,
    blocks: &mut Vec<String>,
) {
    let plain = |t: &markdown::Text| t.spans(style).iter().map(|s| s.text.as_ref()).collect();
    let mut index = 0;
    visit_leaves(items, &mut |leaf| {
        match leaf {
            Item::Rule => return,
            Item::CodeBlock { lines, .. } => {
                let start = range.start.saturating_sub(index).min(lines.len());
                let end = range.end.saturating_sub(index).min(lines.len());
                blocks.extend(lines[start..end].iter().map(plain));
                index += lines.len();
                return;
            }
            Item::Paragraph(t) | Item::Heading(_, t) | Item::Image { alt: t, .. } => {
                if range.contains(&index) {
                    blocks.push(plain(t));
                }
            }
            Item::DisplayMath(s) => {
                if range.contains(&index) {
                    blocks.push(s.clone());
                }
            }
            Item::Quote(_) | Item::List { .. } | Item::Table { .. } => unreachable!("visit_leaves"),
        }
        index += 1;
    });
}

fn fence_width_lines(code: &str, count: usize, plain: bool) -> Option<Vec<usize>> {
    let mut widths = Vec::new();
    let mut seen = HashSet::new();
    let mut widest = BTreeMap::<usize, (usize, usize)>::new();
    let mut n = 0;
    for (i, line) in code.lines().enumerate() {
        n += 1;
        let body = line.trim_start_matches('\t');
        if body.bytes().all(|b| (b' '..=b'~').contains(&b)) {
            let at = widest.entry(line.len() - body.len()).or_insert((0, i));
            if body.len() > at.0 {
                *at = (body.len(), i);
            }
        } else {
            if line
                .chars()
                .any(|c| (c.is_control() && c != '\t') || matches!(c, '\u{2028}' | '\u{2029}'))
            {
                return None;
            }
            if !plain || seen.insert(line) {
                widths.push(i);
            }
        }
        if widest.len() + widths.len() > MIN_ITEMS {
            return None;
        }
    }
    if n != count {
        return None;
    }
    widths.extend(widest.into_values().map(|(_, i)| i));
    Some(widths)
}

pub type Heights = HashMap<usize, f32>;
pub struct Window {
    list: List,
    starts: Vec<usize>,
    code_starts: Vec<usize>,
    pub known: Heights,
    fences: BTreeMap<usize, Vec<usize>>,
    pending: Cell<Option<Geometry>>,
}

#[derive(Clone, Debug)]
pub struct Geometry {
    offset: f32,
    viewport: f32,
    measured: Vec<(usize, f32)>,
}

impl Geometry {
    pub fn save_heights(self, known: &mut Heights) {
        known.extend(self.measured);
    }
}

impl Window {
    pub fn sync(window: &mut Option<Self>, items: &[Item], from: usize, size: f32) {
        if items.len() < MIN_ITEMS
            && !items.iter().any(
                |item| matches!(item, Item::CodeBlock { lines, .. } if lines.len() >= MIN_ITEMS),
            )
        {
            *window = None;
            return;
        }
        let window = window.get_or_insert_with(|| Self {
            list: List::with_overscan(OVERSCAN),
            starts: vec![0],
            code_starts: vec![0],
            known: Heights::new(),
            fences: BTreeMap::new(),
            pending: Cell::new(None),
        });
        let from = from.min(window.list.order.len());
        window.fences.split_off(&from);
        window.starts.truncate(from + 1);
        window.code_starts.truncate(from + 1);
        let mut code = window.code_starts[from];
        let mut next = window.starts[from];
        if items.len() < window.list.order.len() {
            window.known.retain(|&i, _| i < items.len());
        }
        window.list.replace_tail(
            from,
            items[from..].iter().enumerate().map(|(j, item)| {
                if let Item::CodeBlock {
                    code,
                    lines,
                    language,
                    ..
                } = item
                    && lines.len() >= MIN_ITEMS
                    && let Some(widths) = fence_width_lines(code, lines.len(), language.is_none())
                {
                    window.fences.insert(from + j, widths);
                }
                let start = next;
                visit_leaves(std::slice::from_ref(item), &mut |leaf| {
                    next += match leaf {
                        Item::Rule => 0,
                        Item::CodeBlock { lines, .. } => {
                            code += 1;
                            lines.len()
                        }
                        _ => 1,
                    };
                });
                window.starts.push(next);
                window.code_starts.push(code);
                let lines = match item {
                    Item::Table { rows, .. } => 1 + rows.len(),
                    _ => (next - start).max(1),
                };
                let line = iced::widget::text::LineHeight::default()
                    .to_absolute(size.into())
                    .0;
                (from + j, line * lines as f32 + size)
            }),
        );
    }

    pub fn restore<Id: Copy + Eq + std::hash::Hash>(
        &mut self,
        known: Heights,
        outer: &List<Id>,
        position: usize,
        follow_end: bool,
    ) {
        self.list.offset = 0.;
        for (&i, &h) in &known {
            self.list.measure(i, h);
        }
        self.known = known;
        self.list.viewport = outer.viewport;
        self.list.offset = if follow_end {
            let below = outer.total() - outer.prefix(position + 1);
            (self.list.total() + below - outer.viewport_height()).max(0.)
        } else {
            outer.offset - outer.prefix(position)
        };
    }

    pub fn visible(&self) -> std::ops::Range<usize> {
        self.list.visible()
    }

    pub fn view<'a>(
        &'a self,
        items: &'a [Item],
        settings: markdown::Settings,
        viewer: &Viewer<'a>,
    ) -> Element<'a, Message> {
        let reveal = viewer
            .find
            .reveal
            .and(viewer.find.active)
            .map(|hit| hit.block);
        let range = self.range(reveal);
        let has_fence = self.fences.range(range.clone()).next().is_some();
        viewer.start_block(self.starts[range.start]);
        viewer.start_code(self.code_starts[range.start]);
        self.rows(range, has_fence, |i| {
            let item = if let Item::CodeBlock { code, lines, .. } = &items[i]
                && let Some(widths) = self.fences.get(&i)
            {
                let (range, pitch) = self.fence_lines(i, lines.len(), settings.code_size, reveal);
                viewer.windowed_code(settings, code, lines, range, widths, pitch)
            } else {
                markdown::item(viewer, settings, &items[i], i)
            };
            let gap = if i + 1 == items.len() {
                0.
            } else {
                settings.spacing.0
            };
            container(item)
                .padding(Padding::default().bottom(gap))
                .into()
        })
    }

    pub fn first_code(&self, item: usize) -> usize {
        self.code_starts[item]
    }

    pub fn is_windowed_fence(&self, item: usize) -> bool {
        self.fences.contains_key(&item)
    }

    pub fn fence_lines(
        &self,
        item: usize,
        count: usize,
        size: iced::Pixels,
        reveal: Option<usize>,
    ) -> (Range<usize>, f32) {
        let pitch = iced::widget::text::LineHeight::default()
            .to_absolute(size)
            .0;
        let top = self.list.prefix(item) + size.0 * 1.25;
        let height = self.list.viewport_height();
        let mut offset = self.list.offset - top;
        if let Some(line) = reveal.and_then(|block| block.checked_sub(self.starts[item]))
            && line < count
            && !(offset..offset + height).contains(&(line as f32 * pitch))
        {
            offset = line as f32 * pitch - height / 2.;
        }
        let span = ((height + 2. * OVERSCAN) / pitch).ceil() as usize + 1;
        let first = (((offset - OVERSCAN) / pitch) as usize).min(count.saturating_sub(span));
        (first..(first + span).min(count), pitch)
    }

    pub fn range(&self, reveal: Option<usize>) -> Range<usize> {
        let range = self.visible();
        if let Some(at) = reveal {
            let item = self.starts.partition_point(|&start| start <= at) - 1;
            if !range.contains(&item) {
                return self
                    .list
                    .visible_at(self.list.prefix(item), self.list.viewport_height());
            }
        }
        range
    }

    fn rows<'a>(
        &'a self,
        range: Range<usize>,
        track_inside_row: bool,
        row: impl Fn(usize) -> Element<'a, Message>,
    ) -> Element<'a, Message> {
        #[derive(Clone, Copy, PartialEq, Eq, Hash)]
        enum RowKey {
            Top,
            Item(usize),
            Bottom,
        }
        let mut rows = vec![(
            RowKey::Top,
            space().height(self.list.prefix(range.start)).into(),
        )];
        rows.extend(range.clone().map(|i| (RowKey::Item(i), row(i))));
        rows.push((
            RowKey::Bottom,
            space()
                .height((self.list.total() - self.list.prefix(range.end)).max(0.))
                .into(),
        ));
        crate::transcript_viewport::observe_layout(keyed_column(rows), move |layout, viewport| {
            let offset = viewport.y - layout.bounds().y;
            let measured: Vec<_> = range
                .clone()
                .zip(layout.children().skip(1))
                .map(|(i, child)| (i, child.bounds().height.max(1.)))
                .filter(|(i, height)| (self.list.height(*i) - height).abs() >= 0.5)
                .collect();
            self.pending.set(
                (self.list.visible_at(offset, viewport.height) != range
                    || !measured.is_empty()
                    || track_inside_row
                        && ((self.list.offset - offset).abs() >= 1.
                            || self.list.viewport != viewport.height))
                    .then_some(Geometry {
                        offset,
                        viewport: viewport.height,
                        measured,
                    }),
            );
            None
        })
    }

    pub fn observe_row<'a>(
        &'a self,
        row: Element<'a, Message>,
        expected: f32,
        report: impl Fn(f32, Option<Geometry>) -> Message + 'a,
    ) -> Element<'a, Message> {
        crate::transcript_viewport::observe_layout(row, move |layout, _| {
            let height = layout.bounds().height;
            let geometry = self.pending.take();
            (geometry.is_some() || (height - expected).abs() >= 0.5)
                .then(|| report(height, geometry))
        })
    }

    pub fn update(&mut self, geometry: Geometry) -> f32 {
        self.list.viewport = geometry.viewport;
        self.list.offset = geometry.offset;
        for (i, height) in geometry.measured {
            self.known.insert(i, height);
            self.list.measure(i, height);
        }
        self.list.offset - geometry.offset
    }
}

pub struct Prompt {
    pub window: Window,
    text: Rc<chat_selection::PromptText>,
    plain: bool,
    attachment_rows: BTreeMap<usize, usize>,
    preview: RefCell<Option<PromptPreview>>,
    question_previews: RefCell<HashMap<usize, QuestionPreview>>,
    cells: BTreeMap<usize, (CellRole, usize)>,
}

pub struct PromptView {
    pub entry: usize,
    pub size: f32,
    pub colors: &'static theme::Colors,
    pub selection: chat_selection::Shared,
    pub find: Paint,
    pub expanded: bool,
}

struct PromptPreview {
    width: f32,
    size: f32,
    cut: Option<Rc<PromptCut>>,
}

struct PromptCut {
    row: usize,
    runs: Vec<Range<usize>>,
}

#[derive(Clone, Copy)]
struct QuestionPreview {
    width: f32,
    size: f32,
    len: usize,
    ellipsis: bool,
}

#[derive(Clone, Copy)]
enum CellRole {
    Question,
    Answer,
}

impl CellRole {
    fn top_padding(self, row: usize) -> f32 {
        match self {
            Self::Question if row == 0 => 0.,
            Self::Question => 12.,
            Self::Answer => 4.,
        }
    }
}

const ICON_GAP: f32 = 8.;

impl Prompt {
    const MIN_BYTES: usize = 8 * 1024;

    pub fn new(source: std::sync::Arc<radar_core::store::Entry>, width: f32, size: f32) -> Self {
        let mut list = List::with_overscan(OVERSCAN);
        let mut starts = Vec::new();
        let line_height = iced::widget::text::LineHeight::default()
            .to_absolute(size.into())
            .0;
        let mut attachment_rows = BTreeMap::new();
        let radar_core::store::EntryKind::User {
            questionnaire,
            attachments,
            ..
        } = &source.kind
        else {
            unreachable!("user prompt")
        };
        let text_width = if questionnaire.is_some() {
            width - size - ICON_GAP
        } else {
            width
        };
        let columns = (text_width / (size * 0.5)).max(1.);
        let mut cells = BTreeMap::new();
        let mut heights = Vec::new();
        let mut add_cell = |bytes: Range<usize>, role: Option<CellRole>, indices: Range<usize>| {
            let first = starts.len();
            if let Some(role) = role {
                cells.insert(first, (role, bytes.end));
            }
            if matches!(role, Some(CellRole::Question)) {
                starts.push(bytes.start);
                heights.push(line_height + CellRole::Question.top_padding(first));
                return;
            }
            let text = &source.text[bytes.clone()];
            for line in chat_selection::hard_lines(text) {
                if role.is_none() && line.start == text.len() {
                    break;
                }
                let padding = if starts.len() == first {
                    role.map_or(0., |r| r.top_padding(first))
                } else {
                    0.
                };
                starts.push(bytes.start + line.start);
                heights.push((line.len() as f32 / columns).ceil().max(1.) * line_height + padding);
            }
            for index in indices {
                attachment_rows.insert(starts.len(), index);
                starts.push(bytes.end);
                heights.push(
                    attachments[index].image().map_or(line_height, |m| {
                        (m.height as f32).min(crate::image_view::THUMBNAIL_MAX_HEIGHT)
                    }) + 8.,
                );
            }
        };
        if let Some(reply) = questionnaire {
            for pair in &reply.pairs {
                add_cell(pair.question.clone(), Some(CellRole::Question), 0..0);
                add_cell(
                    pair.answer.clone(),
                    Some(CellRole::Answer),
                    pair.attachments.clone(),
                );
            }
        } else {
            add_cell(0..source.text.len(), None, 0..0);
        }
        list.reset(heights.into_iter().enumerate());
        starts.push(source.text.len());
        Self {
            plain: questionnaire.is_none()
                && source.text.len() < Self::MIN_BYTES
                && !source
                    .text
                    .contains(|c| c != '\n' && chat_selection::hard_break(c)),
            cells,
            preview: RefCell::new(None),
            attachment_rows,
            question_previews: RefCell::default(),
            window: Window {
                list,
                starts,
                code_starts: Vec::new(),
                known: Heights::new(),
                fences: BTreeMap::new(),
                pending: Cell::new(None),
            },
            text: Rc::new(chat_selection::PromptText::new(source)),
        }
    }

    fn range(&self, find: &Paint) -> Range<usize> {
        self.window
            .range(find.reveal.and(find.active).map(|hit| hit.start))
    }

    pub fn visible_attachments(
        &self,
        find: &Paint,
        expanded: bool,
        width: f32,
        size: f32,
    ) -> impl Iterator<Item = usize> + '_ {
        self.attachment_rows
            .range(if !expanded && let Some(cut) = self.cut(width, size) {
                0..cut.row + 1
            } else {
                self.range(find)
            })
            .map(|(_, index)| *index)
    }

    fn question_label(
        &self,
        bytes: Range<usize>,
        entry: usize,
        size: f32,
        muted: iced::Color,
        selection: chat_selection::Shared,
        paint: Paint,
    ) -> Element<'_, Message> {
        let line_height = iced::widget::text::LineHeight::default().to_absolute(size.into());
        let question = &self.text.entry().text[bytes.clone()];
        let start = bytes.start;
        let label = if paint.active.is_some_and(|hit| bytes.contains(&hit.start)) {
            self.text
                .chunk(bytes, entry, (size, muted), Length::Fill, selection, paint)
        } else {
            responsive(move |available| {
                let width = available.width;
                let mut previews = self.question_previews.borrow_mut();
                let fit = previews
                    .get(&start)
                    .copied()
                    .filter(|fit| fit.width == width && fit.size == size)
                    .unwrap_or_else(|| {
                        let (prefix, ellipsis) =
                            crate::ellipsized_text::preview_prefix(question, width, size);
                        let fit = QuestionPreview {
                            width,
                            size,
                            len: prefix.len(),
                            ellipsis,
                        };
                        previews.insert(start, fit);
                        fit
                    });
                let preview = self.text.chunk(
                    start..start + fit.len,
                    entry,
                    (size, muted),
                    Length::Shrink,
                    selection.clone(),
                    paint.clone(),
                );
                if fit.len == question.len() {
                    return preview;
                }
                let preview = if fit.ellipsis {
                    row![preview, text("…").size(size)].into()
                } else {
                    preview
                };
                tooltip(
                    preview,
                    container(
                        text(question)
                            .size(12)
                            .wrapping(text::Wrapping::WordOrGlyph),
                    )
                    .max_width(600),
                    tooltip::Position::Top,
                )
                .style(theme::card)
                .into()
            })
            .height(line_height)
            .into()
        };
        container(label)
            .style(move |_| container::Style::default().color(muted))
            .into()
    }

    fn row<'a>(
        &'a self,
        i: usize,
        folded: Option<&PromptCut>,
        attachment_view: &impl Fn(usize) -> Element<'a, Message>,
        view: &PromptView,
    ) -> Element<'a, Message> {
        let PromptView {
            entry,
            size,
            colors,
            ref selection,
            ref find,
            expanded,
        } = *view;
        let muted = colors.muted;
        if let Some(index) = self.attachment_rows.get(&i) {
            let row = container(attachment_view(*index))
                .padding(Padding::ZERO.top(8.).left(size + ICON_GAP))
                .into();
            let Some(frame) = find.frame.clone() else {
                return row;
            };
            let at = chat_selection::Position {
                entry,
                block: 0,
                byte: self.window.starts[i],
            };
            return crate::transcript_viewport::observe_layout(row, move |layout, viewport| {
                if layout.bounds().intersects(viewport) {
                    frame.include(at, at);
                }
                None
            });
        }
        let mut paint = find.clone();
        let start = self.window.starts[i];
        let end = self.window.starts[i + 1];
        let cell = self.cells.range(..=i).next_back();
        let bytes = start..cell.map_or(end, |(_, (_, limit))| end.min(*limit));
        if paint.active.is_none_or(|h| !bytes.contains(&h.start)) {
            paint.reveal = None;
        }
        let text = if matches!(cell, Some((_, (CellRole::Question, _)))) {
            if !expanded {
                paint.active = None;
            }
            self.question_label(bytes, entry, size, muted, selection.clone(), paint)
        } else if let Some(cut) = folded.filter(|cut| cut.row == i && !cut.runs.is_empty()) {
            iced::widget::Column::with_children(cut.runs.iter().map(|run| {
                self.text.chunk(
                    start + run.start..start + run.end,
                    entry,
                    (size, colors.accent),
                    Length::Shrink,
                    selection.clone(),
                    paint.clone(),
                )
            }))
            .into()
        } else {
            self.text.chunk(
                bytes,
                entry,
                (size, colors.accent),
                Length::Fill,
                selection.clone(),
                paint,
            )
        };
        let Some((&first, &(role, _))) = cell else {
            return text;
        };
        if i != first {
            return container(text)
                .padding(Padding::ZERO.left(size + ICON_GAP))
                .into();
        }
        let icon = match role {
            CellRole::Question => Icon::MessageCircleQuestionMark.colored(size, muted),
            CellRole::Answer => Icon::MessageCircleCheck.view(size),
        };
        let line_height = iced::widget::text::LineHeight::default().to_absolute(size.into());
        row![container(icon).center_y(line_height), text]
            .spacing(ICON_GAP)
            .padding(Padding::ZERO.top(role.top_padding(first)))
            .into()
    }

    pub fn view<'a>(
        &'a self,
        attachment_view: impl Fn(usize) -> Element<'a, Message> + 'a,
        view: PromptView,
    ) -> Element<'a, Message> {
        responsive(move |available| {
            let cut = self.cut(available.width, view.size);
            let folded = cut.as_deref().filter(|_| !view.expanded);
            let row = |i| self.row(i, folded, &attachment_view, &view);
            let body = if let Some(cut) = folded {
                let preview = iced::widget::Column::with_children((0..=cut.row).map(row));
                let fade_lines = self
                    .attachment_rows
                    .range(..=cut.row)
                    .next_back()
                    .map_or(2, |(&tile, _)| (cut.row - tile).min(2));
                if fade_lines == 0 {
                    preview.into()
                } else {
                    let line = text::LineHeight::default().to_absolute(view.size.into());
                    let fade = container(space::horizontal().height(fade_lines as f32 * line.0))
                        .style(theme::prompt_fade);
                    stack![preview, container(fade).align_bottom(Length::Fill)].into()
                }
            } else if self.plain {
                chat_selection::prompt_find(
                    self.text.entry(),
                    view.colors.accent,
                    view.size,
                    view.selection.clone(),
                    view.entry,
                    view.find.clone(),
                )
            } else {
                self.window.rows(self.range(&view.find), false, row)
            };
            if cut.is_none() {
                return body;
            }
            let label = if view.expanded {
                "Show less"
            } else {
                "Read more"
            };
            let label = text(label).size(14).font(iced::Font {
                weight: iced::font::Weight::Medium,
                ..iced::Font::DEFAULT
            });
            let divider = |angle| {
                container(space::horizontal().height(theme::BORDER_WIDTH))
                    .style(move |theme| theme::prompt_divider(theme, angle))
            };
            let disclosure = theme::button(
                row![divider(90.), label, divider(270.)]
                    .spacing(12)
                    .align_y(iced::Center),
            )
            .padding(Padding::ZERO.top(10.))
            .style(theme::prompt_disclosure)
            .on_press(Message::TogglePrompt(self.text.entry().id.clone()));
            iced::widget::column![body, disclosure]
                .width(available.width)
                .into()
        })
        .width(if self.plain {
            Length::Shrink
        } else {
            Length::Fill
        })
        .height(Length::Shrink)
        .into()
    }

    fn cut(&self, width: f32, size: f32) -> Option<Rc<PromptCut>> {
        let mut cached = self.preview.borrow_mut();
        if let Some(fit) = cached.as_ref()
            && fit.width == width
            && fit.size == size
        {
            return fit.cut.clone();
        }
        let cut = self.preview_cut(width, size).map(Rc::new);
        *cached = Some(PromptPreview {
            width,
            size,
            cut: cut.clone(),
        });
        cut
    }

    fn preview_cut(&self, width: f32, size: f32) -> Option<PromptCut> {
        let width = if self.cells.is_empty() {
            width
        } else {
            width - size - ICON_GAP
        };
        let mut remaining = PROMPT_PREVIEW_LINES;
        for (row, starts) in self.window.starts.windows(2).enumerate() {
            let start = starts[0];
            let cell = self.cells.range(..=row).next_back();
            let end = cell.map_or(starts[1], |(_, (_, limit))| starts[1].min(*limit));
            if self.attachment_rows.contains_key(&row)
                || matches!(cell, Some((_, (CellRole::Question, _))))
            {
                remaining -= 1;
            } else {
                let value =
                    self.text.entry().text[start..end].trim_end_matches(chat_selection::hard_break);
                if let Some(runs) = wrapped_prefix(value, width, size, &mut remaining) {
                    return Some(PromptCut { row, runs });
                }
            }
            if remaining == 0 && row + 1 < self.window.list.order.len() {
                return Some(PromptCut {
                    row,
                    runs: Vec::new(),
                });
            }
        }
        None
    }
}

fn wrapped_prefix(
    line: &str,
    width: f32,
    size: f32,
    remaining: &mut usize,
) -> Option<Vec<Range<usize>>> {
    use iced::advanced::text::{Paragraph as _, Renderer, Span, Wrapping};
    use unicode_segmentation::UnicodeSegmentation;
    type Paragraph = <iced::Renderer as Renderer>::Paragraph;

    let mut count = 256;
    loop {
        let end = line
            .grapheme_indices(true)
            .nth(count)
            .map_or(line.len(), |(i, _)| i);
        let spans = [Span::<()>::new(&line[..end])];
        let paragraph = Paragraph::with_spans(iced::advanced::Text {
            content: &spans,
            bounds: iced::Size::new(width.max(0.), f32::INFINITY),
            size: size.into(),
            font: iced::Font::DEFAULT,
            line_height: Default::default(),
            align_x: Default::default(),
            align_y: iced::alignment::Vertical::Top,
            shaping: iced::advanced::text::Shaping::Advanced,
            wrapping: Wrapping::WordOrGlyph,
        });
        let runs = || paragraph.buffer().layout_runs();
        let used = runs().take(*remaining + 1).count();
        if used > *remaining {
            return Some(
                runs()
                    .take(*remaining)
                    .map(|run| {
                        let start = run.glyphs.iter().map(|g| g.start).min().unwrap_or(0);
                        let end = run.glyphs.iter().map(|g| g.end).max().unwrap_or(start);
                        start..end
                    })
                    .collect(),
            );
        }
        if end == line.len() {
            *remaining -= used;
            return None;
        }
        count *= 2;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repeated_unicode_separators_keep_plain_logs_windowed() {
        let log: String = (0..=MIN_ITEMS)
            .map(|i| format!("── request trace ──\nGET /items/{i} 200\n"))
            .collect();
        let content = markdown::Content::parse(&format!("```\n{log}```"));
        let mut window = None;
        Window::sync(&mut window, content.items(), 0, 14.);
        assert!(window.unwrap().is_windowed_fence(0));
    }

    #[test]
    fn streamed_suffix_and_late_reference_report_the_first_reparsed_item() {
        let mut content = markdown::Content::parse("First\n\n[guide][later]\n\nThird\n\nTail");
        let tail = content.items().len() - 1;
        assert_eq!(content.push_str(" grows"), tail);
        assert_eq!(
            content.push_str("\n\n[later]: https://example.org/guide\n"),
            1
        );
        let Item::Paragraph(guide) = &content.items()[1] else {
            panic!("link paragraph")
        };
        assert!(
            guide
                .spans(markdown::Style::from(&iced::Theme::Dark))
                .iter()
                .any(|span| span.link.as_deref() == Some("https://example.org/guide"))
        );
    }
}
