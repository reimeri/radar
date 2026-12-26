use crate::ui::copy::{EntryCopy, Part};
use iced::{
    Element, Pixels, Task,
    widget::{container, svg, tooltip},
};
use lru::LruCache;
use std::{collections::VecDeque, num::NonZeroUsize};

const MAX_SOURCE: usize = 8192;
const CACHE_ENTRIES: usize = 64;

#[derive(Clone, Debug)]
pub struct Formula {
    handle: svg::Handle,
    width: f32,
    height: f32,
}

fn typeset(source: &str) -> Option<Formula> {
    use ratex_layout::{LayoutOptions, layout, to_display_list, validate_layout};
    use ratex_types::math_style::MathStyle;
    let body = source[2..source.len() - 2].trim();
    if body.is_empty() || source.len() > MAX_SOURCE {
        return None;
    }
    let ast = ratex_parser::parser::parse(body).ok()?;
    let boxes = layout(
        &ast,
        &LayoutOptions::default().with_style(MathStyle::Display),
    );
    validate_layout(&boxes).ok()?;
    let list = to_display_list(&boxes);
    let width = list.width + 0.2;
    let height = list.height + list.depth + 0.2;
    if !(0.0..=128.).contains(&width) || !(0.0..=32.).contains(&height) || list.items.len() > 2048 {
        return None;
    }
    let svg = ratex_svg::render_to_svg_with_color_syntax(
        &list,
        &ratex_svg::SvgOptions {
            embed_glyphs: true,
            font_size: 40.,
            padding: 4.,
            ..Default::default()
        },
        ratex_svg::SvgColorSyntax::Rgb,
    );
    if svg.len() > 512 * 1024 {
        return None;
    }
    Some(Formula {
        handle: svg::Handle::from_memory(svg.into_bytes()),
        width: width as f32,
        height: height as f32,
    })
}

#[derive(Clone, Debug)]
pub struct Rendered(String, Option<Formula>);

pub struct Cache {
    completed: std::cell::RefCell<LruCache<String, Option<Formula>>>,
    queue: VecDeque<String>,
    active: Option<String>,
}
impl Default for Cache {
    fn default() -> Self {
        Self {
            completed: LruCache::new(NonZeroUsize::new(CACHE_ENTRIES).unwrap()).into(),
            queue: VecDeque::new(),
            active: None,
        }
    }
}

impl Cache {
    pub fn request(&mut self, source: String) -> Task<Rendered> {
        if self.completed.get_mut().get(&source).is_some()
            || self.active.as_ref() == Some(&source)
            || self.queue.len() >= CACHE_ENTRIES
            || self.queue.contains(&source)
        {
            return Task::none();
        }
        self.queue.push_back(source);
        self.next()
    }

    fn next(&mut self) -> Task<Rendered> {
        if self.active.is_some() {
            return Task::none();
        }
        let Some(source) = self.queue.pop_front() else {
            return Task::none();
        };
        self.active = Some(source.clone());
        Task::future(async move {
            let input = source.clone();
            let result = tokio::task::spawn_blocking(move || typeset(&input)).await;
            Rendered(source, result.ok().flatten())
        })
    }

    pub fn update(&mut self, Rendered(src, result): Rendered) -> Task<Rendered> {
        self.active = None;
        self.completed.get_mut().put(src, result);
        self.next()
    }

    pub fn leave_session(&mut self) {
        self.queue.clear();
    }

    pub fn view<'a>(
        &self,
        entry: EntryCopy<'a>,
        block: usize,
        source: &'a str,
        size: Pixels,
        literal: Element<'a, crate::ui::Message>,
    ) -> Element<'a, crate::ui::Message> {
        match self.completed.borrow_mut().get(source) {
            Some(Some(formula)) => formula.view(source, size, entry, block),
            Some(None) => literal,
            None if source.len() <= MAX_SOURCE && self.queue.len() < CACHE_ENTRIES => {
                iced::widget::sensor(literal)
                    .key_ref(source)
                    .anticipate(120.)
                    .on_show(move |_| crate::ui::Message::RequestEquation(source.to_owned()))
                    .into()
            }
            None => literal,
        }
    }
}

impl Formula {
    fn view<'a>(
        &self,
        source: &'a str,
        size: Pixels,
        entry: EntryCopy<'a>,
        block: usize,
    ) -> Element<'a, crate::ui::Message> {
        let em = (size.0 * 1.42).min((256_000. / (self.width * self.height)).sqrt());
        let glyph = svg(self.handle.clone())
            .width(self.width * em)
            .height(self.height * em)
            .style(|theme, _| svg::Style {
                color: Some(crate::theme::colors(theme).text),
            });
        let copy = crate::theme::button(glyph)
            .padding(4)
            .style(iced::widget::button::text)
            .on_press_with(move || entry.message(Part::Equation(block), source));
        container(crate::scrollbar::horizontal(
            tooltip(
                copy,
                entry.label(Part::Equation(block)),
                tooltip::Position::FollowCursor,
            )
            .style(crate::theme::footer_surface),
        ))
        .width(iced::Fill)
        .into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chat_selection;
    use iced::widget::markdown::{Content, Item};

    const EXAMPLE: &str = include_str!("fixtures/search-chance.md");

    fn formulas(content: &Content) -> Vec<String> {
        let mut out = Vec::new();
        crate::message_window::visit_leaves(content.items(), &mut |item| {
            if let Item::DisplayMath(src) = item {
                out.push(src.clone());
            }
        });
        out
    }

    #[test]
    fn streamed_display_blocks_preserve_raw_tex_and_do_not_consume_prose() {
        let example = EXAMPLE.trim_end();
        let mut content = Content::parse("Before\n");
        for c in example[..example.len() - 1].chars() {
            content.push_str(c.encode_utf8(&mut [0; 4]));
        }
        assert!(formulas(&content).is_empty());
        content.push_str("]\nAfter\n$$x^2$$\n");
        assert_eq!(formulas(&content), [example, "$$x^2$$"]);
        let viewer = chat_selection::Viewer::new(Default::default(), 0).with_blocks();
        let _ = iced::widget::markdown::view_with(content.items(), iced::Theme::Dark, &viewer);
        let blocks = viewer.blocks.into_inner();
        assert_eq!(
            blocks.iter().map(|b| b.text.as_str()).collect::<Vec<_>>(),
            ["Before", example, "After", "$$x^2$$"]
        );
    }

    #[test]
    fn delimiters_respect_markdown_blocks_and_leave_inline_math_alone() {
        let content = Content::parse(
            r#"Inline $x$ or $$x$$ or `\[x\]`, and $10.
```tex
\[
x^2
\]
```

    $$indented code$$

> $$
> \begin{pmatrix} 1 & 2 \\ 3 & 4 \end{pmatrix}
> $$

\[unfinished: \text{10\%}
"#,
        );
        let formulas = formulas(&content);
        assert_eq!(
            formulas,
            [r"$$
\begin{pmatrix} 1 & 2 \\ 3 & 4 \end{pmatrix}
$$"]
        );
        assert!(matches!(content.items().last(), Some(Item::Paragraph(_))));
        let viewer = chat_selection::Viewer::new(Default::default(), 0).with_blocks();
        let _ = iced::widget::markdown::view_with(content.items(), iced::Theme::Dark, &viewer);
        assert_eq!(
            viewer.blocks.borrow().last().unwrap().text,
            r"\[unfinished: \text{10\%}"
        );
    }

    #[test]
    fn unfinished_equation_does_not_swallow_the_next_paragraph() {
        let mut content = Content::parse("$$x\n");
        content.push_str("\n# Later\n\n$$y$$");
        assert!(matches!(
            content.items(),
            [Item::Paragraph(_), Item::Heading(..), Item::DisplayMath(_)]
        ));
    }

    #[tokio::test]
    async fn worker_deduplicates_requests_and_handles_unsupported_input() {
        use iced::futures::StreamExt;
        async fn finish(task: Task<Rendered>) -> Rendered {
            let mut stream = iced_runtime::task::into_stream(task).unwrap();
            while let Some(action) = stream.next().await {
                if let iced_runtime::Action::Output(result) = action {
                    return result;
                }
            }
            panic!("missing equation result");
        }
        let mut cache = Cache::default();
        let first = EXAMPLE.trim_end().to_owned();
        let work = cache.request(first.clone());
        let bad = r"$$\radarUnknownMacro{x}$$";
        assert!(iced_runtime::task::into_stream(cache.request(bad.into())).is_none());
        assert!(iced_runtime::task::into_stream(cache.request(first.clone())).is_none());
        let rendered = finish(work).await;
        assert_eq!(rendered.0, first);
        assert!(rendered.1.is_some());
        let unsupported = finish(cache.update(rendered)).await;
        assert_eq!(unsupported.0, bad);
        assert!(unsupported.1.is_none());
        assert!(iced_runtime::task::into_stream(cache.update(unsupported)).is_none());
        for source in [first, bad.into()] {
            assert!(iced_runtime::task::into_stream(cache.request(source)).is_none());
        }
    }
}
