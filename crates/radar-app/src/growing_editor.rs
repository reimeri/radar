use crate::{
    scrollbar,
    spellcheck::{self, Mark},
    theme,
};
use iced::{
    Element, Event, Length, Rectangle, Size, Theme,
    advanced::{
        Clipboard, Layout, Renderer as _, Shell, Widget,
        graphics::{
            color,
            mesh::{self, Renderer as _},
            text::{cosmic_text::LayoutRun, editor::cluster_x},
        },
        layout, renderer,
        text::Highlighter,
        widget::{Operation, Tree, tree},
    },
    mouse,
    widget::{TextEditor, text_editor},
};

pub(crate) const PADDING: f32 = 12.;

pub struct Spelling<'a, Message> {
    document: &'a spellcheck::Document,
    request: Box<dyn Fn(spellcheck::Request) -> Message + 'a>,
}

impl<'a, Message> Spelling<'a, Message> {
    pub fn new(
        document: &'a spellcheck::Document,
        request: impl Fn(spellcheck::Request) -> Message + 'a,
    ) -> Self {
        Self {
            document,
            request: Box::new(request),
        }
    }
}

pub fn growing_editor<'a, Message: Clone + 'a, H: Highlighter>(
    editor: TextEditor<'a, H, Message>,
    content: &'a text_editor::Content,
    spelling: Option<Spelling<'a, Message>>,
    inline: Option<Element<'a, Message>>,
    on_scroll: impl Fn(ScrollTo) -> Message + 'a,
    scroll_lines: fn(&Message) -> Option<i32>,
) -> Element<'a, Message> {
    Element::new(GrowingEditor {
        editor: editor.padding(editor_padding()),
        content,
        spelling,
        inline,
        on_scroll: Box::new(on_scroll),
        scroll_lines,
    })
}

struct GrowingEditor<'a, Message, H: Highlighter> {
    editor: TextEditor<'a, H, Message>,
    content: &'a text_editor::Content,
    spelling: Option<Spelling<'a, Message>>,
    inline: Option<Element<'a, Message>>,
    on_scroll: Box<dyn Fn(ScrollTo) -> Message + 'a>,
    scroll_lines: fn(&Message) -> Option<i32>,
}

pub(crate) fn editor_padding() -> iced::Padding {
    iced::Padding::new(PADDING).right(scrollbar::GUTTER + theme::SCROLLBAR_EDGE_INSET)
}

fn marked_spans(
    row: &LayoutRun<'_>,
    marks: &[Mark],
    typing_at: Option<text_editor::Position>,
    clip: std::ops::Range<f32>,
    mut visit: impl FnMut(&Mark, f32, f32),
) {
    let first = marks.partition_point(|mark| mark.line < row.line_i);
    let marks = &marks[first..];
    let marks = &marks[..marks.partition_point(|mark| mark.line == row.line_i)];
    if marks.is_empty() {
        return;
    }

    for cluster in row
        .glyphs
        .chunk_by(|a, b| a.start == b.start && a.end == b.end)
    {
        if !cluster
            .iter()
            .any(|g| g.x < clip.end && g.x + g.w > clip.start)
        {
            continue;
        }
        let glyph = &cluster[0];
        let first = marks.partition_point(|mark| mark.bytes.end <= glyph.start);
        for mark in marks[first..]
            .iter()
            .take_while(|mark| mark.bytes.start < glyph.end)
        {
            if typing_at.is_some_and(|at| {
                at.line == row.line_i && mark.bytes.start < at.column && at.column <= mark.bytes.end
            }) {
                continue;
            }
            let a = cluster_x(cluster, row.text, mark.bytes.start.max(glyph.start));
            let b = cluster_x(cluster, row.text, mark.bytes.end.min(glyph.end));
            let left = a.min(b).max(clip.start);
            let right = a.max(b).min(clip.end);
            if left < right {
                visit(mark, left, right);
            }
        }
    }
}

pub fn editor_menu(
    field: spellcheck::Field,
    content: &text_editor::Content,
    document: Option<&spellcheck::Document>,
    point: iced::Point,
) -> spellcheck::Request {
    if let Some(document) = document
        && let Some(mark) = content
            .with_editor(|editor| mark_at(editor, &document.marks, document.typing_at, point))
    {
        return spellcheck::Request::Menu(spellcheck::Target {
            revision: document.revision(),
            mark,
        });
    }
    spellcheck::Request::Edit(field)
}

fn mark_at(
    editor: &iced::advanced::graphics::text::Editor,
    marks: &[Mark],
    typing_at: Option<text_editor::Position>,
    point: iced::Point,
) -> Option<Mark> {
    let row = editor
        .buffer()
        .layout_runs()
        .find(|row| (row.line_top..row.line_top + row.line_height).contains(&point.y))?;
    let mut hit = None;
    marked_spans(
        &row,
        marks,
        typing_at,
        point.x..point.x.next_up(),
        |mark, _, _| hit = Some(mark.clone()),
    );
    hit
}

fn underline_spans(
    editor: &iced::advanced::graphics::text::Editor,
    marks: &[Mark],
    typing_at: Option<text_editor::Position>,
    clip: std::ops::Range<f32>,
    mut draw: impl FnMut(f32, f32, f32),
) {
    let mut spans = Vec::new();
    for row in editor.buffer().layout_runs() {
        marked_spans(&row, marks, typing_at, clip.clone(), |_, left, right| {
            spans.push((left, right))
        });
        spans.sort_unstable_by(|a, b| a.0.total_cmp(&b.0));
        let y = (row.line_y + 2.).min(row.line_top + row.line_height - 2.);
        let mut spans = spans.drain(..).peekable();
        while let Some((left, mut right)) = spans.next() {
            while let Some((_, next)) = spans.next_if(|(x, _)| *x <= right) {
                right = right.max(next);
            }
            draw(left, y, right - left);
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ScrollTo {
    line: usize,
    fraction: f32,
}

impl ScrollTo {
    pub fn apply(self, content: &mut text_editor::Content) {
        content.with_editor_mut(|editor| editor.scroll_to(self.line, self.fraction));
    }
}

#[derive(Default)]
struct State {
    row_ends: Vec<f32>,
    line_height: f32,
    content_height: f32,
    offset: f32,
    drag: Option<f32>,
    hovered: bool,
    window_blurred: bool,
}

struct Scrollbar {
    track: Rectangle,
    thumb: Rectangle,
    max_offset: f32,
}

impl State {
    fn measure(&mut self, content: &text_editor::Content) {
        content.with_editor(|editor| {
            let buffer = editor.buffer();
            let metrics = buffer.metrics();
            let width = buffer.size().0.expect("laid-out editor width");
            self.row_ends.clear();
            let mut rows = 0.;
            let mut offset_rows = 0.;
            for (i, line) in buffer.lines.iter().enumerate() {
                if i == buffer.scroll().line {
                    offset_rows = rows;
                }
                let count = line.layout_opt().as_ref().map_or_else(
                    || {
                        (line.text().len() as f32 * metrics.font_size * 0.5
                            / width.max(metrics.font_size))
                        .ceil()
                        .max(1.)
                    },
                    |layout| layout.len() as f32,
                );
                rows += count;
                self.row_ends.push(rows);
            }
            self.line_height = metrics.line_height;
            self.content_height = rows * metrics.line_height;
            self.offset = offset_rows * metrics.line_height + buffer.scroll().vertical;
        });
    }

    fn scrollbar(&self, bounds: Rectangle) -> Option<Scrollbar> {
        let track = Rectangle {
            x: bounds.x + bounds.width - theme::SCROLLBAR_EDGE_INSET - theme::SCROLLBAR_WIDTH,
            y: bounds.y + PADDING,
            width: theme::SCROLLBAR_WIDTH,
            height: (bounds.height - 2. * PADDING).max(0.),
        };
        let max_offset = self.content_height - track.height;
        if max_offset < 0.5 || track.height == 0. {
            return None;
        }
        let height = (track.height * track.height / self.content_height)
            .max(20.)
            .min(track.height);
        Some(Scrollbar {
            track,
            thumb: Rectangle {
                x: track.x + (theme::SCROLLBAR_WIDTH - theme::SCROLLBAR_THUMB_WIDTH) / 2.,
                y: track.y + (track.height - height) * (self.offset / max_offset).clamp(0., 1.),
                width: theme::SCROLLBAR_THUMB_WIDTH,
                height,
            },
            max_offset,
        })
    }
}

impl<Message: Clone, H: Highlighter> Widget<Message, Theme, iced::Renderer>
    for GrowingEditor<'_, Message, H>
{
    fn tag(&self) -> tree::Tag {
        tree::Tag::of::<State>()
    }

    fn state(&self) -> tree::State {
        tree::State::new(State::default())
    }

    fn children(&self) -> Vec<Tree> {
        let mut children = vec![Tree::new(
            &self.editor as &dyn Widget<Message, Theme, iced::Renderer>,
        )];
        children.extend(self.inline.iter().map(Tree::new));
        children
    }

    fn diff(&self, tree: &mut Tree) {
        let editor = &self.editor as &dyn Widget<Message, Theme, iced::Renderer>;
        if let Some(inline) = &self.inline {
            tree.diff_children(&[editor, inline.as_widget()]);
        } else {
            tree.diff_children(&[editor]);
        }
    }

    fn size(&self) -> Size<Length> {
        Widget::size(&self.editor)
    }

    fn layout(
        &mut self,
        tree: &mut Tree,
        renderer: &iced::Renderer,
        limits: &layout::Limits,
    ) -> layout::Node {
        let node = self.editor.layout(&mut tree.children[0], renderer, limits);
        tree.state.downcast_mut::<State>().measure(self.content);
        if let Some(inline) = &mut self.inline {
            let layer = inline.as_widget_mut().layout(
                &mut tree.children[1],
                renderer,
                &layout::Limits::new(Size::ZERO, node.size()),
            );
            layout::Node::with_children(node.size(), vec![layer])
        } else {
            node
        }
    }

    fn operate(
        &mut self,
        tree: &mut Tree,
        layout: Layout<'_>,
        renderer: &iced::Renderer,
        operation: &mut dyn Operation,
    ) {
        self.editor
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
        match event {
            Event::Window(iced::window::Event::Unfocused) => {
                state.window_blurred = true;
                state.drag = None;
            }
            Event::Window(iced::window::Event::Focused) => state.window_blurred = false,
            _ => {}
        }
        if let Some(spelling) = &self.spelling {
            let document = spelling.document;
            if let Event::Window(iced::window::Event::RedrawRequested(now)) = event
                && layout.bounds().intersects(viewport)
            {
                let editor = tree.children[0]
                    .state
                    .downcast_ref::<text_editor::State<H>>();
                let focused = !state.window_blurred && editor.is_focused();
                if let Some(request) = document.on_redraw(self.content, *now, focused, shell) {
                    shell.publish((spelling.request)(request));
                }
            }
        }
        let scrollbar = state.scrollbar(layout.bounds());
        let hovered = scrollbar
            .as_ref()
            .is_some_and(|bar| cursor.is_over(bar.track));
        if state.hovered != hovered {
            state.hovered = hovered;
            shell.request_redraw();
        }
        if let Some(bar) = scrollbar {
            let seek = match event {
                Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)) if hovered => {
                    let y = cursor.position().expect("hovered scrollbar").y;
                    let grab = if cursor.is_over(bar.thumb) {
                        y - bar.thumb.y
                    } else {
                        bar.thumb.height / 2.
                    };
                    state.drag = Some(grab);
                    Some(y - grab)
                }
                Event::Mouse(mouse::Event::CursorMoved { position }) => {
                    state.drag.map(|grab| position.y - grab)
                }
                Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left))
                    if state.drag.take().is_some() =>
                {
                    shell.capture_event();
                    shell.request_redraw();
                    return;
                }
                _ => None,
            };
            if let Some(top) = seek {
                let travel = bar.track.height - bar.thumb.height;
                let target = if travel > 0. {
                    ((top - bar.track.y) / travel).clamp(0., 1.) * bar.max_offset
                } else {
                    0.
                };
                if target != state.offset {
                    let request = if top <= bar.track.y {
                        ScrollTo {
                            line: 0,
                            fraction: 0.,
                        }
                    } else if top >= bar.track.y + travel {
                        ScrollTo {
                            line: state.row_ends.len() - 1,
                            fraction: 1.,
                        }
                    } else {
                        let row = target / state.line_height;
                        let line = state.row_ends.partition_point(|&end| end <= row);
                        if line == state.row_ends.len() {
                            ScrollTo {
                                line: line - 1,
                                fraction: 1.,
                            }
                        } else {
                            let start = if line == 0 {
                                0.
                            } else {
                                state.row_ends[line - 1]
                            };
                            ScrollTo {
                                line,
                                fraction: (row - start) / (state.row_ends[line] - start),
                            }
                        }
                    };
                    shell.publish((self.on_scroll)(request));
                    state.offset = target;
                }
                shell.capture_event();
                shell.request_redraw();
                return;
            }
        } else {
            state.drag = None;
        }
        if let Some(inline) = &mut self.inline {
            inline.as_widget_mut().update(
                &mut tree.children[1],
                event,
                layout.children().next().unwrap(),
                cursor,
                renderer,
                clipboard,
                shell,
                viewport,
            );
            if shell.is_event_captured() {
                return;
            }
        }
        let mut messages = Vec::new();
        let mut child_shell = Shell::new(&mut messages);
        self.editor.update(
            &mut tree.children[0],
            event,
            layout,
            cursor,
            renderer,
            clipboard,
            &mut child_shell,
            viewport,
        );
        let pending_lines = std::cell::Cell::new(0);
        shell.merge(child_shell, |message| {
            if let Some(lines) = (self.scroll_lines)(&message) {
                pending_lines.set(pending_lines.get() + lines);
            }
            message
        });
        state.offset += pending_lines.get() as f32 * state.line_height;
    }

    fn mouse_interaction(
        &self,
        tree: &Tree,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
        renderer: &iced::Renderer,
    ) -> mouse::Interaction {
        let state = tree.state.downcast_ref::<State>();
        if state.drag.is_some()
            || state
                .scrollbar(layout.bounds())
                .is_some_and(|bar| cursor.is_over(bar.track))
        {
            mouse::Interaction::None
        } else if let Some(inline) = &self.inline
            && let interaction = inline.as_widget().mouse_interaction(
                &tree.children[1],
                layout.children().next().unwrap(),
                cursor,
                viewport,
                renderer,
            )
            && interaction != mouse::Interaction::None
        {
            interaction
        } else {
            self.editor
                .mouse_interaction(&tree.children[0], layout, cursor, viewport, renderer)
        }
    }

    fn draw(
        &self,
        tree: &Tree,
        renderer: &mut iced::Renderer,
        theme: &Theme,
        style: &renderer::Style,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
    ) {
        self.editor.draw(
            &tree.children[0],
            renderer,
            theme,
            style,
            layout,
            cursor,
            viewport,
        );
        if let Some(spelling) = &self.spelling
            && !spelling.document.marks.is_empty()
        {
            let text_bounds = layout.bounds().shrink(editor_padding());
            if let Some(clip) = text_bounds.intersection(viewport) {
                let packed = color::pack(theme::colors(theme).danger);
                let mut vertices = Vec::new();
                let mut indices = Vec::new();
                self.content.with_editor(|editor| {
                    let left = clip.x - text_bounds.x;
                    underline_spans(
                        editor,
                        &spelling.document.marks,
                        spelling.document.typing_at,
                        left..left + clip.width,
                        |x, y, width| {
                            let mut offset = 0.;
                            let mut high = true;
                            while offset < width {
                                let step = (width - offset).min(2.);
                                let x0 = text_bounds.x + x + offset;
                                let y0 = text_bounds.y + y + if high { 0. } else { 1. };
                                let x1 = x0 + step;
                                let y1 = y0 + 1.;
                                let base = vertices.len() as u32;
                                vertices.extend([[x0, y0], [x1, y0], [x1, y1], [x0, y1]].map(
                                    |position| mesh::SolidVertex2D {
                                        position,
                                        color: packed,
                                    },
                                ));
                                indices.extend_from_slice(&[
                                    base,
                                    base + 1,
                                    base + 2,
                                    base,
                                    base + 2,
                                    base + 3,
                                ]);
                                offset += step;
                                high = !high;
                            }
                        },
                    );
                });
                if !indices.is_empty() {
                    renderer.with_layer(clip, |renderer| {
                        renderer.draw_mesh(mesh::Mesh::Solid {
                            buffers: mesh::Indexed { vertices, indices },
                            transformation: iced::Transformation::IDENTITY,
                            clip_bounds: clip,
                        });
                    });
                }
            }
        }

        if let Some(inline) = &self.inline {
            inline.as_widget().draw(
                &tree.children[1],
                renderer,
                theme,
                style,
                layout.children().next().unwrap(),
                cursor,
                viewport,
            );
        }
        let state = tree.state.downcast_ref::<State>();
        if let Some(bar) = state.scrollbar(layout.bounds())
            && let Some(clip) = layout.bounds().intersection(viewport)
        {
            let thumb = crate::scrollbar::thumb(theme, state.hovered || state.drag.is_some());
            renderer.with_layer(clip, |renderer| {
                renderer.fill_quad(
                    renderer::Quad {
                        bounds: bar.thumb,
                        border: thumb.border,
                        ..Default::default()
                    },
                    thumb.background,
                );
            });
        }
    }

    fn overlay<'b>(
        &'b mut self,
        tree: &'b mut Tree,
        layout: Layout<'b>,
        renderer: &iced::Renderer,
        viewport: &Rectangle,
        translation: iced::Vector,
    ) -> Option<iced::advanced::overlay::Element<'b, Message, Theme, iced::Renderer>> {
        self.inline.as_mut()?.as_widget_mut().overlay(
            &mut tree.children[1],
            layout.children().next().unwrap(),
            renderer,
            viewport,
            translation,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use iced::advanced::graphics::text as graphics_text;
    use iced::advanced::text::highlighter::PlainText;
    use iced::{Point, advanced::clipboard, keyboard};
    use text_editor::{Action, Content, Edit, Motion};

    const LINE_HEIGHT: f32 = 19.5;
    const VISIBLE_ROWS: usize = 10;

    #[derive(Debug, Clone, PartialEq)]
    enum Message {
        Editor(Action),
        Scroll(ScrollTo),
    }

    fn view(content: &Content) -> Element<'_, Message> {
        growing_editor(
            text_editor(content)
                .size(15)
                .line_height(iced::widget::text::LineHeight::Absolute(LINE_HEIGHT.into()))
                .min_height(2. * LINE_HEIGHT)
                .max_height(VISIBLE_ROWS as f32 * LINE_HEIGHT + 2. * PADDING)
                .on_action(Message::Editor),
            content,
            None,
            None,
            Message::Scroll,
            |action| match action {
                Message::Editor(Action::Scroll { lines }) => Some(*lines),
                _ => None,
            },
        )
    }

    struct Editor {
        content: Content,
        tree: Tree,
        renderer: iced::Renderer,
    }

    impl Editor {
        fn new(value: &str) -> Self {
            let content = Content::with_text(value);
            let tree = Tree::new(view(&content).as_widget());
            Self {
                content,
                tree,
                renderer: crate::test_renderer::new(16.),
            }
        }

        fn layout(&mut self, width: f32) -> layout::Node {
            self.layout_in(width, 600.)
        }

        fn layout_in(&mut self, width: f32, height: f32) -> layout::Node {
            let mut view = view(&self.content);
            self.tree.diff(view.as_widget());
            view.as_widget_mut().layout(
                &mut self.tree,
                &self.renderer,
                &layout::Limits::new(Size::ZERO, Size::new(width, height)),
            )
        }

        fn bar(&self, node: &layout::Node) -> Option<Scrollbar> {
            self.tree
                .state
                .downcast_ref::<State>()
                .scrollbar(node.bounds())
        }

        fn events(&mut self, node: &layout::Node, events: &[(Event, Point)]) -> Vec<Message> {
            let mut messages = Vec::new();
            {
                let mut view = view(&self.content);
                for (event, point) in events {
                    view.as_widget_mut().update(
                        &mut self.tree,
                        event,
                        Layout::new(node),
                        mouse::Cursor::Available(*point),
                        &self.renderer,
                        &mut clipboard::Null,
                        &mut Shell::new(&mut messages),
                        &node.bounds(),
                    );
                }
            }
            for message in &messages {
                match message {
                    Message::Editor(action) => self.content.perform(action.clone()),
                    Message::Scroll(scroll) => scroll.apply(&mut self.content),
                }
            }
            messages
        }
    }

    fn press() -> Event {
        Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left))
    }
    fn release() -> Event {
        Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left))
    }

    fn shaped_editor(value: &str, width: f32, height: f32) -> graphics_text::Editor {
        use iced::advanced::text::Editor as _;
        let mut editor = graphics_text::Editor::with_text(value);
        layout_shaped_editor(&mut editor, width, height);
        editor
    }

    fn layout_shaped_editor(editor: &mut graphics_text::Editor, width: f32, height: f32) {
        use iced::advanced::text::Editor as _;
        editor.update(
            Size::new(width, height),
            iced::Font::with_name("DejaVu Sans"),
            iced::Pixels(15.),
            iced::widget::text::LineHeight::Absolute(LINE_HEIGHT.into()),
            iced::advanced::text::Wrapping::default(),
            &mut PlainText,
        );
    }

    fn first_row_width(value: &str) -> f32 {
        shaped_editor(value, 200., 100.)
            .buffer()
            .layout_runs()
            .next()
            .unwrap()
            .line_w
    }

    fn ligature_bounds(
        editor: &graphics_text::Editor,
        value: &str,
        start: usize,
        end: usize,
    ) -> (f32, f32, bool) {
        let cluster: Vec<_> = editor
            .buffer()
            .layout_runs()
            .flat_map(|run| run.glyphs)
            .filter(|glyph| glyph.start == start && glyph.end == end)
            .collect();
        assert!(
            !cluster.is_empty(),
            "fixture {value:?} must form a ligature"
        );
        let left = cluster.iter().map(|g| g.x).reduce(f32::min).unwrap();
        let right = cluster.iter().map(|g| g.x + g.w).reduce(f32::max).unwrap();
        (left, right, cluster[0].level.is_rtl())
    }

    fn caret(editor: &graphics_text::Editor) -> Point {
        use iced::advanced::text::{Editor as _, editor::Selection};
        let Selection::Caret(point) = editor.selection() else {
            panic!("expected an unselected caret");
        };
        point
    }

    #[test]
    fn spelling_spans_follow_wrapped_shaped_rows_and_scroll() {
        let value = "mispelt misstep\nsecond";
        let marks = [
            Mark {
                line: 0,
                bytes: 0..7,
            },
            Mark {
                line: 0,
                bytes: 8..15,
            },
            Mark {
                line: 1,
                bytes: 0..6,
            },
        ];
        let mut editor = shaped_editor(value, 62., 2. * LINE_HEIGHT);
        let spans = |editor: &graphics_text::Editor, marks: &[Mark], typing_at| {
            let mut spans = Vec::new();
            underline_spans(editor, marks, typing_at, 0.0..62.0, |x, y, width| {
                spans.push((x, y, width))
            });
            spans
        };

        let wrapped = spans(&editor, &marks[..2], None);
        assert_eq!(wrapped.len(), 2, "both words should paint");
        assert!(
            wrapped[1].1 - wrapped[0].1 >= LINE_HEIGHT - 0.1,
            "different wrapped rows"
        );
        for ((x, y, _), row) in wrapped.iter().zip(editor.buffer().layout_runs()) {
            assert_eq!(row.line_i, 0);
            assert!(x.abs() < 0.1 && *y > row.line_y && *y < row.line_top + row.line_height);
        }
        assert_eq!(
            spans(
                &editor,
                &marks[..2],
                Some(text_editor::Position {
                    line: 0,
                    column: 15
                })
            ),
            wrapped[..1],
            "suppress only the word being typed",
        );

        let second_row = editor.buffer().layout_runs().nth(1).unwrap();
        let inside = Point::new(
            second_row.line_w / 2.,
            second_row.line_top + second_row.line_height / 2.,
        );
        assert_eq!(
            mark_at(&editor, &marks, None, inside),
            Some(marks[1].clone())
        );
        assert_eq!(
            mark_at(
                &editor,
                &marks,
                Some(text_editor::Position {
                    line: 0,
                    column: 15
                }),
                inside
            ),
            None
        );
        assert_eq!(
            mark_at(
                &editor,
                &marks,
                None,
                Point::new(second_row.line_w + 1., inside.y)
            ),
            None
        );

        editor.scroll_to(1, 0.);
        let scrolled = spans(&editor, &marks, None);
        assert_eq!(
            mark_at(&editor, &marks, None, Point::new(1., LINE_HEIGHT / 2.)),
            Some(marks[2].clone())
        );
        let plain = shaped_editor("second", 62., 2. * LINE_HEIGHT);
        let row = plain.buffer().layout_runs().next().unwrap();
        assert_eq!(scrolled.len(), 1);
        assert!((scrolled[0].2 - row.line_w).abs() < 0.1);
        assert!(scrolled[0].1 > row.line_y && scrolled[0].1 < LINE_HEIGHT);
    }

    #[test]
    fn spelling_only_emits_visible_parts_of_an_oversized_row() {
        let text = "mispelt,".repeat(2_000);
        let editor = shaped_editor(&text, 120., LINE_HEIGHT);
        let marks: Vec<_> = (0..text.len())
            .step_by(8)
            .map(|at| Mark {
                line: 0,
                bytes: at..at + 7,
            })
            .collect();
        let row = editor.buffer().layout_runs().next().unwrap();
        assert!(row.line_w > 1_000.);
        let mut count = 0;
        underline_spans(&editor, &marks, None, 10.0..90.0, |x, _, width| {
            assert!(x >= 10. && x + width <= 90.);
            count += 1;
        });
        assert!((1..marks.len()).contains(&count));
    }

    #[test]
    fn ligature_carets_follow_graphemes_wrapping_bidi_and_scroll() {
        use iced::advanced::text::Editor as _;
        let near = |a: Point, b: Point| (a.x - b.x).abs() < 0.5 && (a.y - b.y).abs() < 0.5;

        for (value, start, middle, end, forward, backward) in [
            (
                "Let's implement the fix",
                20,
                21,
                22,
                Motion::Right,
                Motion::Left,
            ),
            ("a\u{301}fix", 3, 4, 5, Motion::Right, Motion::Left),
            ("لا", 0, 2, 4, Motion::Left, Motion::Right),
        ] {
            let mut editor = shaped_editor(value, 400., 100.);
            let (left, right, rtl) = ligature_bounds(&editor, value, start, end);
            editor.perform(Action::Move(Motion::DocumentStart));
            while editor.cursor().position.column < start {
                editor.perform(Action::Move(forward));
            }
            let mut positions = Vec::new();
            for column in [start, middle, end] {
                assert_eq!(editor.cursor().position.column, column, "{value:?}");
                let point = caret(&editor);
                assert!(
                    point.x >= left - 0.5 && point.x <= right + 0.5,
                    "{value:?}: {point:?} outside {left}..={right}"
                );
                positions.push(point);
                if column != end {
                    editor.perform(Action::Move(forward));
                }
            }
            if rtl {
                assert!(positions[0].x > positions[1].x && positions[1].x > positions[2].x);
            } else {
                assert!(positions[0].x < positions[1].x && positions[1].x < positions[2].x);
            }
            for (column, point) in [(middle, positions[1]), (start, positions[0])] {
                editor.perform(Action::Move(backward));
                assert_eq!(editor.cursor().position.column, column);
                assert!(near(caret(&editor), point));
            }
            if start == 3 {
                editor.perform(Action::Move(backward));
                assert_eq!(
                    editor.cursor().position.column,
                    0,
                    "do not split combining marks"
                );
            }
        }

        let mut editor = shaped_editor("x لَا", 200., 100.);
        editor.perform(Action::Move(Motion::DocumentEnd));
        let p_end = caret(&editor);
        editor.perform(Action::Move(Motion::Left));
        assert_eq!(editor.cursor().position.column, 6);
        let p_mid = caret(&editor);
        editor.perform(Action::Move(Motion::Left));
        assert_eq!(editor.cursor().position.column, 2);
        let p_start = caret(&editor);
        assert!(p_end.x < p_mid.x && p_mid.x < p_start.x);
        editor.perform(Action::Move(Motion::Right));
        assert!(near(caret(&editor), p_mid));
        editor.perform(Action::Move(Motion::Right));
        assert!(near(caret(&editor), p_end));

        let value = "prefix line one\nprefix line two\nLet's implement the fix";
        let full_w = shaped_editor("Let's implement the fix", 400., 100.)
            .buffer()
            .layout_runs()
            .next()
            .unwrap()
            .line_w;
        let wrap_w = full_w * 0.65;
        let viewport_h = 2. * LINE_HEIGHT;
        let mut editor = shaped_editor(value, wrap_w, viewport_h);
        editor.perform(Action::Move(Motion::DocumentEnd));
        layout_shaped_editor(&mut editor, wrap_w, viewport_h);
        editor.perform(Action::Move(Motion::Left));
        let after = caret(&editor);
        editor.perform(Action::Move(Motion::Left));
        let middle = caret(&editor);
        editor.perform(Action::Move(Motion::Left));
        let before = caret(&editor);
        assert!(before.x < middle.x && middle.x < after.x);
        assert!((before.y - middle.y).abs() < 0.5 && (middle.y - after.y).abs() < 0.5);
        assert!(before.y >= 0. && before.y < viewport_h);
        layout_shaped_editor(&mut editor, wrap_w, viewport_h);
        editor.perform(Action::Scroll { lines: -100 });
        layout_shaped_editor(&mut editor, wrap_w, viewport_h);
        assert!((caret(&editor).x - before.x).abs() < 0.5);
        assert!(caret(&editor).y >= viewport_h);

        let fi_w = first_row_width("fi");
        let mut editor = shaped_editor("fifi", fi_w * 1.25, 100.);
        editor.update(
            Size::new(fi_w * 1.25, 100.),
            iced::Font::with_name("DejaVu Sans"),
            iced::Pixels(15.),
            iced::widget::text::LineHeight::Absolute(LINE_HEIGHT.into()),
            iced::advanced::text::Wrapping::Glyph,
            &mut PlainText,
        );
        assert_eq!(editor.buffer().layout_runs().count(), 2);
        editor.perform(Action::Move(Motion::Right));
        editor.perform(Action::Move(Motion::Right));
        assert_eq!(editor.cursor().position.column, 2);
        let previous_row_end = caret(&editor);
        editor.perform(Action::Move(Motion::Right));
        editor.perform(Action::Move(Motion::Left));
        assert_eq!(editor.cursor().position.column, 2);
        let next_row_start = caret(&editor);
        assert!(previous_row_end.x > next_row_start.x);
        assert!(next_row_start.y > previous_row_end.y);

        let mut editor = shaped_editor("fi אב fi", 200., 100.);
        for _ in 0..3 {
            editor.perform(Action::Move(Motion::Right));
        }
        assert_eq!(editor.cursor().position.column, 3);
        let ltr_side = caret(&editor);
        editor.perform(Action::Move(Motion::Right));
        editor.perform(Action::Move(Motion::Left));
        assert_eq!(editor.cursor().position.column, 3);
        let rtl_side = caret(&editor);
        assert!(ltr_side.x < rtl_side.x);

        let fi_space_w = first_row_width("fi ");
        let mut editor = shaped_editor("fi    fi", fi_space_w + 0.5, 100.);
        let runs: Vec<_> = editor.buffer().layout_runs().collect();
        assert_eq!(runs.len(), 2);
        let first_row_end = runs[0].glyphs.iter().map(|g| g.end).max().unwrap();
        let second_row_start = runs[1].glyphs.iter().map(|g| g.start).min().unwrap();
        assert!(first_row_end < second_row_start);
        for _ in 0..first_row_end {
            editor.perform(Action::Move(Motion::Right));
        }
        let row_end = caret(&editor);
        for column in first_row_end + 1..second_row_start {
            editor.perform(Action::Move(Motion::Right));
            assert_eq!(editor.cursor().position.column, column);
            assert!(
                near(caret(&editor), row_end),
                "wrapped-away space stays at the row end"
            );
        }
        editor.perform(Action::Move(Motion::Right));
        let row_start = caret(&editor);
        assert!(row_start.y > row_end.y && row_start.x < row_end.x);
        layout_shaped_editor(&mut editor, fi_space_w + 0.5, LINE_HEIGHT);
        assert!((0.0..LINE_HEIGHT).contains(&caret(&editor).y));
        layout_shaped_editor(&mut editor, fi_space_w + 0.5, 100.);
        for column in (first_row_end..second_row_start).rev() {
            editor.perform(Action::Move(Motion::Left));
            assert_eq!(editor.cursor().position.column, column);
            assert!(near(caret(&editor), row_end));
        }
    }

    fn selection_rectangles(editor: &graphics_text::Editor) -> Vec<Rectangle> {
        use iced::advanced::text::{Editor as _, editor::Selection};
        let Selection::Range(rectangles) = editor.selection() else {
            panic!("expected a selection range");
        };
        rectangles
    }

    #[test]
    fn ligature_selection_covers_individual_graphemes_bidi_and_scroll() {
        use iced::advanced::text::{
            Editor as _,
            editor::{Cursor, Position},
        };
        for (value, start, middle, end, forward, backward) in [
            (
                "Let's implement the fix",
                20,
                21,
                22,
                Motion::Right,
                Motion::Left,
            ),
            ("لا", 0, 2, 4, Motion::Left, Motion::Right),
            ("x لَا", 2, 6, 8, Motion::Right, Motion::Left),
        ] {
            let mut editor = shaped_editor(value, 400., 100.);
            let (left, right, _) = ligature_bounds(&editor, value, start, end);
            let full_width = right - left;
            for (anchor, motion, from, to) in [
                (start, forward, start, middle),
                (middle, forward, middle, end),
                (end, backward, middle, end),
                (middle, backward, start, middle),
            ] {
                editor.perform(Action::Move(Motion::DocumentStart));
                editor.move_to(Cursor {
                    position: Position {
                        line: 0,
                        column: anchor,
                    },
                    selection: None,
                });
                editor.perform(Action::Select(motion));
                assert_eq!(editor.copy().as_deref(), Some(&value[from..to]));
                let rectangles = selection_rectangles(&editor);
                assert_eq!(rectangles.len(), 1, "{value:?} {from}..{to}");
                assert!(rectangles[0].width > 0. && rectangles[0].width < full_width);
                assert!(
                    rectangles[0].x >= left - 0.5
                        && rectangles[0].x + rectangles[0].width <= right + 0.5
                );
            }
            if start == 20 {
                let mid = (left + right) / 2.;
                for (a, b, expected) in [
                    (left, mid, "f"),
                    (mid, right, "i"),
                    (mid, left, "f"),
                    (right, mid, "i"),
                ] {
                    editor.perform(Action::Click(Point::new(a, LINE_HEIGHT / 2.)));
                    editor.perform(Action::Drag(Point::new(b, LINE_HEIGHT / 2.)));
                    assert_eq!(editor.copy().as_deref(), Some(expected));
                    let rectangles = selection_rectangles(&editor);
                    assert_eq!(rectangles.len(), 1);
                    assert!(rectangles[0].width > 0. && rectangles[0].width < full_width);
                }
            }
        }

        let mut editor = shaped_editor("fi אב fi", 200., 100.);
        editor.move_to(Cursor {
            position: Position { line: 0, column: 5 },
            selection: Some(Position { line: 0, column: 1 }),
        });
        assert_eq!(editor.copy().as_deref(), Some("i א"));
        let rectangles = selection_rectangles(&editor);
        assert_eq!(
            rectangles.len(),
            2,
            "do not highlight the unselected bet between the spans"
        );
        assert!(rectangles[0].x + rectangles[0].width < rectangles[1].x);

        let fi_space_w = first_row_width("fi ");
        let wrap_w = fi_space_w + 0.5;
        let mut editor = shaped_editor("prefix\nfi fi\n\nfi", wrap_w, 200.);
        editor.move_to(Cursor {
            position: Position { line: 3, column: 1 },
            selection: Some(Position { line: 1, column: 4 }),
        });
        assert_eq!(editor.copy().as_deref(), Some("i\n\nf"));
        let rectangles = selection_rectangles(&editor);
        assert_eq!(rectangles.len(), 2);
        assert!(rectangles[1].y > rectangles[0].y);
        layout_shaped_editor(&mut editor, wrap_w, 2. * LINE_HEIGHT);
        let scrolled = selection_rectangles(&editor);
        assert_eq!(scrolled.len(), 2);
        let dy0 = rectangles[0].y - scrolled[0].y;
        let dy1 = rectangles[1].y - scrolled[1].y;
        assert!(dy0 > 0. && (dy0 - dy1).abs() < 0.5);
        for (before, after) in rectangles.iter().zip(scrolled) {
            assert!((after.x - before.x).abs() < 0.5);
            assert!((after.width - before.width).abs() < 0.5);
        }
    }

    #[test]
    fn large_paste_and_seeks_shape_only_the_destination_viewport() {
        let value = (0..4000)
            .map(|i| {
                if i % 19 == 0 {
                    format!("Wrapped line {i}: {}", "asymmetric λ words ".repeat(40))
                } else {
                    format!("Short line {i}: λ")
                }
            })
            .collect::<Vec<_>>()
            .join("\n");
        for mounted in [false, true] {
            let mut editor = Editor::new("");
            if mounted {
                editor.layout(400.);
            }
            editor
                .content
                .perform(Action::Edit(Edit::Paste(std::sync::Arc::new(
                    value.clone(),
                ))));
            let mut node = editor.layout(400.);
            let cached = |editor: &Editor| {
                editor.content.with_editor(|editor| {
                    editor
                        .buffer()
                        .lines
                        .iter()
                        .filter(|line| line.layout_opt().is_some())
                        .count()
                })
            };
            assert!(
                cached(&editor) < 64,
                "paste must not shape the offscreen document"
            );
            assert!(
                editor
                    .content
                    .with_editor(|editor| editor.buffer().scroll().line)
                    > 3900
            );
            let cursor = editor.content.cursor();
            for fraction in [0., 0.5, 1.] {
                let before = cached(&editor);
                let bar = editor.bar(&node).unwrap();
                let point = Point::new(
                    bar.track.center_x(),
                    bar.track.y + (fraction * bar.track.height).min(bar.track.height - 0.5),
                );
                editor.events(&node, &[(press(), point), (release(), point)]);
                node = editor.layout(400.);
                assert!(
                    cached(&editor) <= before + 64,
                    "seek must not shape intervening lines"
                );
                assert_eq!(editor.content.cursor(), cursor);
                let bar = editor.bar(&node).unwrap();
                if fraction == 0. {
                    assert_eq!(bar.thumb.y, bar.track.y);
                } else if fraction == 1. {
                    assert!(
                        (bar.thumb.y + bar.thumb.height - bar.track.y - bar.track.height).abs()
                            < 0.01
                    );
                } else {
                    let line = editor
                        .content
                        .with_editor(|editor| editor.buffer().scroll().line);
                    assert!(
                        (800..3200).contains(&line),
                        "middle seek must reach the document interior"
                    );
                }
            }
            assert_eq!(editor.content.text(), value);
        }

        let content: Content = Content::with_text(&value);
        content.with_editor(|editor| {
            assert!(
                editor
                    .buffer()
                    .lines
                    .iter()
                    .all(|line| line.layout_opt().is_none())
            )
        });
    }

    #[test]
    fn focused_draw_after_seek_and_reflow_does_not_shape_or_move_offscreen_caret() {
        use iced::advanced::Renderer as _;
        use iced::advanced::graphics::core::{InputMethod, input_method};
        let mut editor = Editor::new(&"A wrapped line with asymmetric words λ.\n".repeat(1000));
        let node = editor.layout(400.);
        editor.events(
            &node,
            &[
                (press(), Point::new(35., 20.)),
                (release(), Point::new(35., 20.)),
            ],
        );
        editor.content.perform(Action::Edit(Edit::Insert('x')));
        let cursor = editor.content.cursor();
        ScrollTo {
            line: 1000,
            fraction: 1.,
        }
        .apply(&mut editor.content);
        editor.layout(400.);
        let node = editor.layout(180.);
        editor.content.with_editor(|native| {
            assert!(
                native.buffer().lines[cursor.position.line]
                    .layout_opt()
                    .is_none()
            );
        });
        let bounds = node.bounds();
        editor.renderer.reset(bounds);
        view(&editor.content).as_widget().draw(
            &editor.tree,
            &mut editor.renderer,
            &theme::app(),
            &renderer::Style {
                text_color: theme::default_colors().text,
            },
            Layout::new(&node),
            mouse::Cursor::Unavailable,
            &bounds,
        );
        editor.content.with_editor(|native| {
            assert!(
                native.buffer().lines[cursor.position.line]
                    .layout_opt()
                    .is_none(),
                "drawing must not shape the offscreen caret line"
            );
        });
        {
            let mut messages = Vec::new();
            let mut shell = Shell::new(&mut messages);
            view(&editor.content).as_widget_mut().update(
                &mut editor.tree,
                &Event::Window(iced::window::Event::RedrawRequested(
                    std::time::Instant::now(),
                )),
                Layout::new(&node),
                mouse::Cursor::Unavailable,
                &editor.renderer,
                &mut clipboard::Null,
                &mut shell,
                &bounds,
            );
            assert!(
                matches!(shell.input_method(), InputMethod::Enabled { cursor, .. }
                if bounds.contains(cursor.position())),
                "IME needs a bounded enabled anchor"
            );
        }
        assert_eq!(editor.content.cursor(), cursor);
        let mut expected = editor.content.text();
        assert_eq!(cursor.position.line, 0);
        expected.insert(cursor.position.column, '界');
        editor.events(
            &node,
            &[
                (
                    Event::InputMethod(input_method::Event::Opened),
                    Point::ORIGIN,
                ),
                (
                    Event::InputMethod(input_method::Event::Preedit("界".into(), None)),
                    Point::ORIGIN,
                ),
                (
                    Event::InputMethod(input_method::Event::Commit("界".into())),
                    Point::ORIGIN,
                ),
            ],
        );
        editor.layout(180.);
        assert_eq!(editor.content.text(), expected);
        editor.content.with_editor(|native| {
            assert_eq!(
                native.buffer().scroll().line,
                0,
                "IME commit must reveal the caret"
            );
            assert!(
                native
                    .buffer()
                    .lines
                    .iter()
                    .filter(|line| line.layout_opt().is_some())
                    .count()
                    < 64
            );
        });
    }

    #[test]
    fn bulk_paste_preserves_middle_lines_suffix_endings_and_selection_replacement() {
        for inserted in ["first\r\nλ界\r\nlast", "first\nλ界\nlast\n"] {
            let mut editor = Editor::new("prefix-REPLACE-tail\nuntouched λ");
            editor.content.move_to(text_editor::Cursor {
                position: text_editor::Position {
                    line: 0,
                    column: 14,
                },
                selection: Some(text_editor::Position { line: 0, column: 7 }),
            });
            editor
                .content
                .perform(Action::Edit(Edit::Paste(std::sync::Arc::new(
                    inserted.into(),
                ))));
            editor.layout(400.);
            let expected = format!("prefix-{inserted}-tail\nuntouched λ");
            assert_eq!(editor.content.text(), expected);
            assert!(editor.content.cursor().selection.is_none());
            editor.content.perform(Action::Edit(Edit::Insert('!')));
            assert_eq!(
                editor.content.text(),
                format!("prefix-{inserted}!-tail\nuntouched λ")
            );
        }
    }

    #[test]
    fn native_shrink_height_includes_padding_and_matches_the_text_viewport() {
        let content = Content::with_text(&"wrap these words ".repeat(12));
        let padding = iced::Padding::new(6.).bottom(11.);
        let max_height = 4.5 * LINE_HEIGHT + padding.y();
        let mut view: Element<'_, Action> = text_editor(&content)
            .size(15)
            .line_height(iced::widget::text::LineHeight::Absolute(LINE_HEIGHT.into()))
            .padding(padding)
            .height(Length::Shrink)
            .max_height(max_height)
            .into();
        let mut tree = Tree::new(view.as_widget());
        let renderer = crate::test_renderer::new(16.);
        let parent_cap = 2.25 * LINE_HEIGHT + padding.y();
        for (width, parent_height, expected_height) in [
            (100., 500., max_height),
            (100., parent_cap, parent_cap),
            (100., 10., 10.),
            (3000., 500., LINE_HEIGHT + padding.y()),
        ] {
            let node = view.as_widget_mut().layout(
                &mut tree,
                &renderer,
                &layout::Limits::new(Size::ZERO, Size::new(width, parent_height)),
            );
            assert_eq!(node.size().height, expected_height);
            let viewport = node.bounds().shrink(padding);
            content.with_editor(|editor| {
                assert_eq!(
                    editor.buffer().size(),
                    (Some(viewport.width), Some(viewport.height.max(0.)))
                );
            });
        }
    }

    #[test]
    fn editor_reserves_the_same_gutter_before_and_after_overflow() {
        let mut editor = Editor::new("Short draft");
        let mut expected_text_width: Option<f32> = None;
        for (value, overflows) in [
            ("Short draft".to_owned(), false),
            ("Wrapped draft words. ".repeat(200), true),
            ("Short again".to_owned(), false),
        ] {
            editor.content = Content::with_text(&value);
            let node = editor.layout(300.);
            let text_width = editor
                .content
                .with_editor(|editor| editor.buffer().size().0.unwrap());
            assert!(text_width > 0. && text_width < node.size().width);
            if let Some(prev) = expected_text_width {
                assert!((text_width - prev).abs() < 0.5);
            } else {
                expected_text_width = Some(text_width);
            }
            let bar = editor.bar(&node);
            assert_eq!(bar.is_some(), overflows);
            if let Some(bar) = bar {
                assert!(
                    bar.track.x >= PADDING + text_width,
                    "scrollbar track must not overlap text"
                );
                assert!(bar.track.x + bar.track.width <= node.size().width);
            }
        }
    }

    #[test]
    fn scrollbar_tracks_drag_wheel_keyboard_and_shrinking_without_moving_selection() {
        let value = (0..30)
            .map(|i| format!("Line {i}: λ"))
            .collect::<Vec<_>>()
            .join("\n");
        let mut editor = Editor::new(&value);
        let node = editor.layout(400.);
        let overflow_height = node.size().height;
        let bar = editor.bar(&node).unwrap();
        assert!(bar.thumb.height > 0. && bar.thumb.height < bar.track.height);
        assert!((bar.thumb.y - bar.track.y).abs() < 1.);

        editor.events(
            &node,
            &[
                (press(), Point::new(35., 20.)),
                (release(), Point::new(35., 20.)),
            ],
        );
        editor.content.perform(Action::Select(Motion::End));
        let node = editor.layout(400.);
        let cursor = editor.content.cursor();
        assert!(cursor.selection.is_some());
        let end = Point::new(bar.thumb.center_x(), bar.track.y + bar.track.height);
        let messages = editor.events(
            &node,
            &[
                (press(), bar.thumb.center()),
                (
                    Event::Mouse(mouse::Event::CursorMoved { position: end }),
                    end,
                ),
                (release(), end),
            ],
        );
        assert!(
            !messages.is_empty() && messages.iter().all(|m| matches!(m, Message::Scroll(_))),
            "{messages:?}"
        );
        assert_eq!(editor.content.cursor(), cursor);
        let node = editor.layout(400.);
        let bar = editor.bar(&node).unwrap();
        assert!(((bar.thumb.y + bar.thumb.height) - (bar.track.y + bar.track.height)).abs() < 1.);

        editor.events(
            &node,
            &[(
                Event::Mouse(mouse::Event::WheelScrolled {
                    delta: mouse::ScrollDelta::Lines { x: 0., y: 3. },
                }),
                Point::new(35., 20.),
            )],
        );
        let node = editor.layout(400.);
        let moved = editor.bar(&node).unwrap();
        assert!(moved.thumb.y < bar.thumb.y && moved.thumb.y > moved.track.y);

        editor.events(
            &node,
            &[(
                Event::Keyboard(keyboard::Event::KeyPressed {
                    key: keyboard::Key::Named(keyboard::key::Named::End),
                    modified_key: keyboard::Key::Named(keyboard::key::Named::End),
                    physical_key: keyboard::key::Physical::Code(keyboard::key::Code::End),
                    location: keyboard::Location::Standard,
                    modifiers: keyboard::Modifiers::CTRL,
                    text: None,
                    repeat: false,
                }),
                Point::new(35., 20.),
            )],
        );
        let node = editor.layout(400.);
        let bar = editor.bar(&node).unwrap();
        assert!(((bar.thumb.y + bar.thumb.height) - (bar.track.y + bar.track.height)).abs() < 1.);

        let top = Point::new(bar.thumb.center_x(), bar.track.y);
        editor.events(&node, &[(press(), top), (release(), top)]);
        let node = editor.layout(400.);
        let bar = editor.bar(&node).unwrap();
        assert!((bar.thumb.y - bar.track.y).abs() < 1.);
        assert_eq!(editor.content.text(), value);

        editor.content.perform(Action::SelectAll);
        editor.content.perform(Action::Edit(Edit::Backspace));
        let node = editor.layout(400.);
        assert!(node.size().height < overflow_height);
        assert!(editor.bar(&node).is_none());
    }

    #[test]
    fn mixed_wheel_seek_batches_and_fractional_viewports_reach_the_requested_position() {
        let value = ["line"; 30].join("\n");
        let wheel = || {
            (
                Event::Mouse(mouse::Event::WheelScrolled {
                    delta: mouse::ScrollDelta::Lines { x: 0., y: -1. },
                }),
                Point::new(30., 30.),
            )
        };
        let mut reference = Editor::new(&value);
        let node = reference.layout(400.);
        reference.events(&node, &[wheel()]);
        let node = reference.layout(400.);
        let shifted = reference.bar(&node).unwrap().thumb;

        let mut editor = Editor::new(&value);
        let node = editor.layout(400.);
        let initial = editor.bar(&node).unwrap().thumb;
        let point = Point::new(shifted.center_x(), shifted.y + shifted.height * 0.9);
        assert!(shifted.contains(point) && !initial.contains(point));
        editor.events(&node, &[wheel(), (press(), point), (release(), point)]);
        let node = editor.layout(400.);
        let bar = editor.bar(&node).unwrap();
        assert!((bar.thumb.y - shifted.y).abs() < 1.);

        let center = bar.track.center();
        editor.events(&node, &[(press(), center), (release(), center)]);
        let node = editor.layout(400.);
        let bar = editor.bar(&node).unwrap();
        assert!((bar.thumb.center_y() - bar.track.center_y()).abs() < 1.);

        let node = editor.layout_in(400., 212.);
        let bar = editor.bar(&node).unwrap();
        let bottom = Point::new(bar.track.center_x(), bar.track.y + bar.track.height - 1.);
        editor.events(&node, &[(press(), bottom), (release(), bottom)]);
        let node = editor.layout_in(400., 212.);
        let bar = editor.bar(&node).unwrap();
        assert!(((bar.thumb.y + bar.thumb.height) - (bar.track.y + bar.track.height)).abs() < 1.);
    }

    #[test]
    fn wheeling_at_the_end_of_a_wrapped_draft_keeps_the_viewport_stable() {
        let last_line = "Plan the skill.";
        let draft = format!(
            "{}\n\n{last_line}",
            "Select the friendly units. ".repeat(24)
        );
        let mut editor = Editor::new(&draft);
        for (width, overflows) in [(240., true), (1200., false)] {
            editor.layout(width);
            editor.content.perform(Action::Move(Motion::DocumentEnd));
            let node = editor.layout(width);
            assert_eq!(editor.bar(&node).is_some(), overflows);
            let height = node.size().height;
            let initial_bottom = editor.content.with_editor(|native| {
                let row = native.buffer().layout_runs().last().unwrap();
                assert_eq!(row.text, last_line);
                row.line_top + row.line_height
            });
            for _ in 0..2 {
                editor.events(
                    &node,
                    &[(
                        Event::Mouse(mouse::Event::WheelScrolled {
                            delta: mouse::ScrollDelta::Lines { x: 0., y: -1. },
                        }),
                        node.bounds().center(),
                    )],
                );
                let next = editor.layout(width);
                assert!((next.size().height - height).abs() < 1.);
                editor.content.with_editor(|native| {
                    let row = native.buffer().layout_runs().last().unwrap();
                    assert_eq!(row.text, last_line);
                    assert!(((row.line_top + row.line_height) - initial_bottom).abs() < 1.);
                });
            }
        }
    }

    #[test]
    fn scrollbar_uses_wrapped_rows_and_disappears_at_the_limit_or_after_reflow() {
        let mut editor = Editor::new(&["line"; VISIBLE_ROWS].join("\n"));
        let node = editor.layout(400.);
        assert!(editor.bar(&node).is_none());
        editor.content.perform(Action::Move(Motion::DocumentEnd));
        editor.content.perform(Action::Edit(Edit::Enter));
        let node = editor.layout(400.);
        assert!(editor.bar(&node).is_some());

        let value = "A longer sentence with Unicode λ and words. ".repeat(8);
        editor.content = Content::with_text(&value);
        let node = editor.layout(110.);
        assert_eq!(editor.content.line_count(), 1);
        let bar = editor.bar(&node).unwrap();
        assert!(bar.thumb.height < bar.track.height / 2.);
        let bottom = Point::new(bar.thumb.center_x(), bar.track.y + bar.track.height - 1.);
        editor.events(&node, &[(press(), bottom), (release(), bottom)]);
        let node = editor.layout(110.);
        let bar = editor.bar(&node).unwrap();
        assert_eq!(
            bar.thumb.y + bar.thumb.height,
            bar.track.y + bar.track.height
        );

        let node = editor.layout(2400.);
        assert!(editor.bar(&node).is_none());
        assert_eq!(editor.content.text(), value);
    }
}

#[cfg(test)]
#[path = "editor_shaping_tests.rs"]
mod shaping_tests;
