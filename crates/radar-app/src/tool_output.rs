use crate::scrollbar::scroll;
use crate::{
    chat_selection::{self, Position},
    ui::Message,
};
use iced::{
    Element,
    widget::{sensor, space},
};
use std::{cell::RefCell, ops::Range, rc::Rc};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

const LINE_HEIGHT: f32 = 17.;
const MAX_HEIGHT: f32 = 340.;
#[derive(Clone, Debug)]
pub enum Event {
    Resize(f32),
    Scroll(f32),
}
#[derive(Clone, PartialEq, Eq, Hash)]
enum Row {
    Top,
    Text(usize),
    Bottom,
}

pub struct Output {
    name: String,
    raw: bool,
    headings: Vec<Range<usize>>,
    input: String,
    output: String,
    text: Rc<RefCell<chat_selection::ToolText>>,
    rows: Vec<Range<usize>>,
    columns: usize,
    offset: f32,
}
fn document(name: &str, input: &str, output: &str, raw: bool) -> (String, Vec<Range<usize>>) {
    let mut text = String::new();
    let mut headings = Vec::new();
    let mut section = |title: &str, body: &str| {
        if !text.is_empty() {
            text.push_str("\n\n");
        }
        let start = text.len();
        text.push_str(title);
        headings.push(start..text.len());
        text.push('\n');
        text.push_str(body);
    };
    if raw {
        section("Raw input", input);
    }
    let parsed = serde_json::from_str::<serde_json::Value>(input).ok();
    if name == "exec_command"
        && let Some(serde_json::Value::Object(args)) = &parsed
        && let Some(serde_json::Value::String(command)) = args.get("cmd")
    {
        section("Command", command);
        let mut arguments = String::new();
        for (key, value) in args.iter().filter(|(key, _)| key.as_str() != "cmd") {
            if !arguments.is_empty() {
                arguments.push('\n');
            }
            arguments.push_str(key);
            arguments.push_str(": ");
            match value {
                serde_json::Value::String(value) => arguments.push_str(value),
                value => {
                    arguments.push_str(&serde_json::to_string_pretty(value).expect("JSON value"))
                }
            }
        }
        if !arguments.is_empty() {
            section("Arguments", &arguments);
        }
    } else {
        let formatted = parsed
            .as_ref()
            .map(|value| serde_json::to_string_pretty(value).expect("JSON value"));
        section("Input", formatted.as_deref().unwrap_or(input));
    }
    section(
        "Output",
        if output.is_empty() {
            "Waiting for output…"
        } else {
            output
        },
    );
    (text, headings)
}

pub fn display(name: &str, input: &str, output: &str, raw: bool) -> String {
    document(name, input, output, raw).0
}

impl Output {
    pub fn new(name: &str, input: &str, output: &str, raw: bool) -> Self {
        let mut view = Self {
            name: name.into(),
            raw,
            headings: vec![],
            input: input.into(),
            output: output.into(),
            text: Rc::new(RefCell::new(chat_selection::ToolText::default())),
            rows: vec![],
            columns: 80,
            offset: 0.,
        };
        view.rebuild();
        view
    }
    pub fn set(&mut self, input: &str, output: &str) {
        if self.input == input && self.output == output {
            return;
        }
        if self.input == input
            && !self.output.is_empty()
            && let Some(delta) = output.strip_prefix(&self.output)
        {
            let prev_len = {
                let mut text = self.text.borrow_mut();
                let prev = text.display.len();
                text.display.push_str(delta);
                text.invalidate_units();
                prev
            };
            self.output.push_str(delta);
            let mut resume = self.rows.pop().map_or(0, |r| r.start);
            let rewind_prev = self.rows.last().is_some_and(|prev| prev.end == resume)
                || (delta.starts_with('\n')
                    && self.text.borrow().display.as_bytes()[prev_len - 1] == b'\r'
                    && resume == prev_len);
            if rewind_prev && let Some(prev_row) = self.rows.pop() {
                resume = prev_row.start;
            }
            self.reflow_from(resume);
            return;
        }
        self.input = input.into();
        self.output = output.into();
        self.rebuild();
    }
    pub fn set_raw(&mut self, raw: bool) {
        self.raw = raw;
        self.offset = 0.;
        self.rebuild();
    }
    fn rebuild(&mut self) {
        let (display, headings) = document(&self.name, &self.input, &self.output, self.raw);
        self.headings = headings;
        {
            let mut text = self.text.borrow_mut();
            text.display = display;
            text.invalidate_units();
        }
        self.reflow();
    }
    fn reflow(&mut self) {
        self.rows.clear();
        self.reflow_from(0);
    }
    fn reflow_from(&mut self, base: usize) {
        let text = self.text.borrow();
        let slice = &text.display[base..];
        let mut start = base;
        let mut width = 0;
        for (rel, cluster) in slice.grapheme_indices(true) {
            let offset = base + rel;
            if matches!(
                cluster,
                "\r\n"
                    | "\r"
                    | "\n"
                    | "\u{1c}"
                    | "\u{1d}"
                    | "\u{1e}"
                    | "\u{85}"
                    | "\u{2028}"
                    | "\u{2029}"
            ) {
                self.rows.push(start..offset);
                start = offset + cluster.len();
                width = 0;
                continue;
            }
            let cells = if cluster == "\t" { 8 } else { cluster.width() };
            if width + cells > self.columns && offset > start {
                self.rows.push(start..offset);
                start = offset;
                width = 0;
            }
            width += cells;
        }
        self.rows.push(start..text.display.len());
        self.offset = self
            .offset
            .min((self.rows.len() as f32 * LINE_HEIGHT - MAX_HEIGHT).max(0.));
    }
    pub fn update(&mut self, event: Event) {
        match event {
            Event::Resize(width) => {
                let columns = ((width - crate::scrollbar::GUTTER - 4.).max(8.) / 8.) as usize;
                if columns != self.columns {
                    self.columns = columns;
                    self.reflow();
                }
            }
            Event::Scroll(offset) => self.offset = offset,
        }
    }
    fn visible(&self) -> Range<usize> {
        let start = (self.offset / LINE_HEIGHT).floor() as usize;
        start.min(self.rows.len())
            ..(start + (MAX_HEIGHT / LINE_HEIGHT).ceil() as usize + 2).min(self.rows.len())
    }
    pub fn view(
        &self,
        id: &str,
        selection: chat_selection::Shared,
        entry: usize,
    ) -> Element<'_, Message> {
        let visible = self.visible();
        let text = self.text.borrow();
        let mut rows: Vec<(Row, Element<'_, Message>)> = vec![(
            Row::Top,
            space().height(visible.start as f32 * LINE_HEIGHT).into(),
        )];
        for range in &self.rows[visible.clone()] {
            rows.push((
                Row::Text(range.start),
                chat_selection::tool_row(
                    &text.display[range.clone()],
                    selection.clone(),
                    Position {
                        entry,
                        block: 0,
                        byte: range.start,
                    },
                    LINE_HEIGHT,
                    self.headings
                        .iter()
                        .any(|heading| heading.contains(&range.start)),
                    self.text.clone(),
                ),
            ));
        }
        rows.push((
            Row::Bottom,
            space()
                .height((self.rows.len() - visible.end) as f32 * LINE_HEIGHT)
                .into(),
        ));
        let scroll_id = id.to_owned();
        let resize_id = id.to_owned();
        sensor(
            scroll(crate::keyed_column::keyed_column(rows))
                .id(format!("tool-output-{id}"))
                .height((self.rows.len() as f32 * LINE_HEIGHT).min(MAX_HEIGHT))
                .on_scroll(move |v| {
                    Message::ToolOutput(scroll_id.clone(), Event::Scroll(v.absolute_offset().y))
                }),
        )
        .on_resize(move |size| Message::ToolOutput(resize_id.clone(), Event::Resize(size.width)))
        .into()
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn narrow_wrap_keeps_clusters_whole_and_skips_line_separators() {
        let mut output = Output::new("test", "", "x👩‍💻🇫🇮\u{2028}z\r\nw", false);
        output.update(Event::Resize(1.));
        let display = &output.text.borrow().display;
        let rows: Vec<_> = output.rows.iter().map(|r| &display[r.clone()]).collect();
        assert!(rows.ends_with(&["x", "👩‍💻", "🇫🇮", "z", "w"]));
        assert!(display.ends_with("🇫🇮\u{2028}z\r\nw"));
    }
    #[test]
    fn details_decode_commands_format_other_tools_and_preserve_raw_bytes() {
        let cmd = "python3 - <<'PY'\n\tprint(\"λ\")\nPY";
        let input = r#"{ "cmd": "python3 - <<'PY'\n\tprint(\"λ\")\nPY", "workdir": "/tmp/a b", "max_output_tokens": 1500 }"#;
        let output = "  indented\tresult λ\r\nOutput\n";
        let formatted = display("exec_command", input, output, false);
        assert!(formatted.contains(cmd));
        assert!(!formatted.contains("\"cmd\""));
        assert!(formatted.contains("workdir: /tmp/a b"));
        assert!(formatted.contains("max_output_tokens: 1500"));
        assert!(formatted.contains(output));

        let with_raw = display("exec_command", input, output, true);
        assert!(with_raw.contains(input));
        assert!(with_raw.contains(&formatted));
        assert!(with_raw.find(input).unwrap() < with_raw.find(cmd).unwrap());

        let other = display(
            "other_tool",
            r#"{"query":"λ","options":{"limit":3}}"#,
            "done",
            false,
        );
        assert!(other.contains("\"query\": \"λ\""));
        assert!(other.contains("\"limit\": 3"));
        assert!(other.contains("done"));
        let query = other
            .lines()
            .position(|line| line.contains("\"query\""))
            .unwrap();
        let limit = other
            .lines()
            .position(|line| line.contains("\"limit\""))
            .unwrap();
        assert_ne!(query, limit);

        let partial = display("exec_command", "{\"cmd\":", "", false);
        assert!(partial.contains("{\"cmd\":"));
    }

    #[test]
    fn scrolling_and_reflow_show_current_tool_text() {
        use iced::{Size, advanced::widget::Operation};
        use iced_runtime::{UserInterface, user_interface::Cache};

        #[derive(Default)]
        struct Texts(Vec<String>);
        impl Operation for Texts {
            fn traverse(&mut self, visit: &mut dyn FnMut(&mut dyn Operation)) {
                visit(self);
            }
            fn text(
                &mut self,
                _: Option<&iced::advanced::widget::Id>,
                _: iced::Rectangle,
                text: &str,
            ) {
                self.0.push(text.to_owned());
            }
        }

        let source: String = (0..100)
            .map(|i| format!("row {i:03} with distinct Unicode λ界e\u{301} and a long suffix\n"))
            .collect();
        let mut output = Output::new("test", "cmd", &source, false);
        let selection = chat_selection::Shared::default();
        let mut renderer = crate::test_renderer::new(16.);
        let mut cache = Cache::new();
        let mut mounted = |output: &Output, width| {
            let mut ui = UserInterface::build(
                output.view("tool", selection.clone(), 0),
                Size::new(width, MAX_HEIGHT),
                std::mem::take(&mut cache),
                &mut renderer,
            );
            let mut texts = Texts::default();
            ui.operate(&renderer, &mut texts);
            cache = ui.into_cache();
            texts.0
        };

        output.update(Event::Resize(700.));
        let initial = mounted(&output, 700.);
        assert!(initial.len() > 2 && initial.len() < source.lines().count());
        assert!(initial.iter().any(|s| s.starts_with("row 000")));
        output.update(Event::Scroll(LINE_HEIGHT * 2.));
        let scrolled = mounted(&output, 700.);
        assert_eq!(&initial[2..], &scrolled[..initial.len() - 2]);
        output.update(Event::Scroll(0.));
        assert_eq!(mounted(&output, 700.), initial);
        output.set("cmd", &source.replacen("row 000", "ROW 000", 1));
        assert!(
            mounted(&output, 700.)
                .iter()
                .any(|s| s.starts_with("ROW 000"))
        );
        output.update(Event::Resize(180.));
        let narrow = mounted(&output, 180.).concat();
        assert!(narrow.contains("ROW 000 with distinct Unicode λ界e\u{301}"));
        assert!(narrow.len() < initial.concat().len());
        output.update(Event::Scroll(1000.));
        assert!(!mounted(&output, 180.).concat().contains("ROW 000"));
        output.set("cmd", "shortened 界");
        assert!(mounted(&output, 180.).concat().ends_with("shortened 界"));
    }

    #[test]
    fn huge_single_line_and_unicode_keep_all_text_but_bound_layout_work() {
        let source = format!("{}\n\nlast λ界e\u{301}", "row-λ-42 ".repeat(1_200));
        let mut output = Output::new("test", "cmd", &source, false);
        output.update(Event::Resize(360.));
        let display = output.text.borrow();
        assert!(display.display.ends_with(&source));
        let mounted_bytes: usize = output.rows[output.visible()].iter().map(Range::len).sum();
        assert!(mounted_bytes > 0 && mounted_bytes < source.len() / 2);
        let rebuilt = output
            .rows
            .iter()
            .map(|range| &display.display[range.clone()])
            .collect::<String>();
        assert_eq!(rebuilt, display.display.replace('\n', ""));
        drop(display);
        output.update(Event::Scroll(
            output.rows.len() as f32 * LINE_HEIGHT - MAX_HEIGHT,
        ));
        assert_eq!(output.visible().end, output.rows.len());
        assert!(
            output.text.borrow().display[output.rows.last().unwrap().clone()]
                .contains("last λ界e\u{301}")
        );

        let mut streamed = Output::new("test", "cmd", "x", false);
        streamed.update(Event::Resize(160.));
        let prefix = format!("{}\u{2648}", "a".repeat(streamed.columns - 1));
        streamed.set("cmd", &prefix);
        let full = format!("{prefix}\u{fe0e}z");
        streamed.set("cmd", &full);
        let mut reopened = Output::new("test", "cmd", &full, false);
        reopened.update(Event::Resize(160.));
        assert_eq!(streamed.rows, reopened.rows);
    }
}
