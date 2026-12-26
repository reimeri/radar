use iced::{
    Task,
    advanced::{Shell, graphics::text::cosmic_text::LineIter},
    task,
    widget::text_editor::{Action, Content, Cursor, Edit, Position},
};
use pulldown_cmark::{Event, LinkType, Options, Parser, Tag};
use std::{
    cell::Cell,
    collections::BTreeMap,
    fs,
    ops::Range,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering::Relaxed},
    },
    time::{Duration, Instant},
};
use tokio::sync::Mutex;
use unicode_segmentation::UnicodeSegmentation as _;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Mark {
    pub line: usize,
    pub bytes: Range<usize>,
}

impl Mark {
    pub fn replace(&self, editor: &mut Content, word: Arc<String>) -> BeforeEdit {
        let at = |column| Position {
            line: self.line,
            column,
        };
        editor.move_to(Cursor {
            position: at(self.bytes.end),
            selection: Some(at(self.bytes.start)),
        });
        let before = BeforeEdit::replacement(editor, word.len());
        editor.perform(Action::Edit(Edit::Paste(word)));
        before
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Field {
    Draft,
    Notes,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Revision {
    pub field: Field,
    id: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Target {
    pub revision: Revision,
    pub mark: Mark,
}

#[derive(Debug, Clone)]
pub struct Report {
    languages: Vec<String>,
    unavailable: Option<String>,
    marks: Vec<Mark>,
}

#[derive(Debug, Clone)]
pub enum Request {
    Check(Revision, String),
    Menu(Target),
    Edit(Field),
}

#[derive(Debug, Clone, Copy)]
pub struct Check {
    field: Option<Field>,
    id: u64,
}

#[derive(Debug, Clone)]
pub enum Message {
    Checked(Check, Result<Report, String>),
    Suggested(Target, Result<Vec<String>, String>),
}

pub struct State {
    dirs: Vec<PathBuf>,
    backend: Arc<Mutex<Backend>>,
    discovery: Job,
    pub languages: Option<Vec<String>>,
    pub unavailable: Option<String>,
    pub draft: Document,
    pub notes: Document,
}

#[derive(Clone, Copy)]
enum Pending {
    OnShow,
    OnFocus(Instant),
}

#[derive(Default)]
struct Job {
    revision: Arc<AtomicU64>,
    task: Option<task::Handle>,
}

impl Job {
    fn cancel(&mut self) {
        self.task = None;
        self.revision.fetch_add(1, Relaxed);
    }

    fn id(&self) -> u64 {
        self.revision.load(Relaxed)
    }
}

pub struct Document {
    field: Field,
    job: Job,
    pending: Cell<Option<Pending>>,
    pub marks: Vec<Mark>,
    pub typing_at: Option<Position>,
}

impl Document {
    fn new(field: Field) -> Self {
        Self {
            field,
            job: Job::default(),
            pending: Cell::new(Some(Pending::OnShow)),
            marks: Vec::new(),
            typing_at: None,
        }
    }

    pub fn revision(&self) -> Revision {
        Revision {
            field: self.field,
            id: self.job.id(),
        }
    }

    pub fn on_redraw<M>(
        &self,
        editor: &Content,
        now: Instant,
        focused: bool,
        shell: &mut Shell<'_, M>,
    ) -> Option<Request> {
        match self.pending.get()? {
            Pending::OnFocus(_) if !focused => return None,
            Pending::OnFocus(deadline) if now < deadline => {
                shell.request_redraw_at(deadline);
                return None;
            }
            _ => {}
        }
        self.pending.set(None);
        (!editor.is_empty()).then(|| Request::Check(self.revision(), snapshot(editor)))
    }

    pub fn update(&mut self, editor: &Content, change: Option<Recheck>) {
        let Some(change) = change else {
            if self.typing_at.is_some_and(|at| {
                let cursor = editor.cursor();
                cursor.position != at || cursor.selection.is_some()
            }) {
                self.typing_at = None;
            }
            return;
        };
        self.job.cancel();
        if !matches!(self.pending.get(), Some(Pending::OnShow)) {
            let deadline = Instant::now() + Duration::from_millis(180);
            self.pending.set(Some(Pending::OnFocus(deadline)));
        }
        if let Some(before) = change.local {
            before.retain_untouched(&mut self.marks, editor);
        } else {
            self.marks.clear();
        }
        self.typing_at = change.typing.then(|| editor.cursor().position);
    }

    pub fn clear(&mut self) {
        self.job.cancel();
        self.pending.set(Some(Pending::OnShow));
        self.typing_at = None;
        self.marks.clear();
    }
}

fn absolute_env(name: &str) -> Option<PathBuf> {
    std::env::var_os(name)
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
}

impl State {
    pub fn new() -> Self {
        let user = absolute_env("XDG_DATA_HOME")
            .or_else(|| absolute_env("HOME").map(|home| home.join(".local/share")))
            .map(|data| data.join("radar/dictionaries"));
        Self::with_dirs(
            user.into_iter()
                .chain(absolute_env("RADAR_DICTIONARY_DIR"))
                .collect(),
        )
    }

    fn with_dirs(dirs: Vec<PathBuf>) -> Self {
        Self {
            dirs,
            backend: Arc::default(),
            discovery: Job::default(),
            languages: None,
            unavailable: None,
            draft: Document::new(Field::Draft),
            notes: Document::new(Field::Notes),
        }
    }

    fn document(&self, field: Field) -> &Document {
        match field {
            Field::Draft => &self.draft,
            Field::Notes => &self.notes,
        }
    }

    fn document_mut(&mut self, field: Field) -> &mut Document {
        match field {
            Field::Draft => &mut self.draft,
            Field::Notes => &mut self.notes,
        }
    }

    pub fn still_marked(&self, target: &Target) -> bool {
        let document = self.document(target.revision.field);
        let mark = &target.mark;
        document.revision() == target.revision
            && document
                .marks
                .binary_search_by_key(&(mark.line, mark.bytes.start, mark.bytes.end), |m| {
                    (m.line, m.bytes.start, m.bytes.end)
                })
                .is_ok()
    }

    pub fn settings_changed(&mut self) {
        self.draft.clear();
        self.notes.clear();
        self.discovery.cancel();
        self.languages = None;
        self.unavailable = None;
    }

    pub fn suggest(&self, target: Target, editor: &Content) -> Task<Message> {
        let backend = self.backend.clone();
        let current = self.document(target.revision.field).job.revision.clone();
        let revision = target.revision;
        let word = editor.with_editor(|e| {
            e.buffer().lines[target.mark.line].text()[target.mark.bytes.clone()].to_owned()
        });
        Task::future(async move {
            let backend = backend.lock_owned().await;
            if current.load(Relaxed) != revision.id {
                return None;
            }
            let choices = tokio::task::spawn_blocking(move || {
                let (_, dictionary) = backend
                    .loaded
                    .as_ref()
                    .expect("marked word has a dictionary");
                let dictionary = dictionary.as_ref().map_err(Clone::clone)?;
                let mut choices = Vec::new();
                dictionary.suggest(&word, &mut choices);
                if choices.is_empty() && word.contains('’') {
                    dictionary.suggest(&word.replace('’', "'"), &mut choices);
                }
                Ok(choices)
            })
            .await
            .unwrap_or_else(|e| {
                Err(format!(
                    "Could not get spelling suggestions: {e}. Right-click the word to retry."
                ))
            });
            Some(Message::Suggested(target, choices))
        })
        .and_then(Task::done)
    }

    pub fn check(
        &mut self,
        request: Option<(Revision, String)>,
        language: Option<String>,
    ) -> Task<Message> {
        let backend = self.backend.clone();
        let dirs = self.dirs.clone();
        let (field, text, job) = match request {
            Some((revision, text)) => {
                let doc = self.document_mut(revision.field);
                if doc.revision() != revision {
                    return Task::none();
                }
                (Some(revision.field), text, &mut doc.job)
            }
            None => {
                self.discovery.cancel();
                (None, String::new(), &mut self.discovery)
            }
        };
        let check = Check {
            field,
            id: job.id(),
        };
        let current = job.revision.clone();
        let (task, handle) = Task::future(async move {
            let mut backend = backend.lock_owned().await;
            let result = tokio::task::spawn_blocking(move || {
                let latest = || current.load(Relaxed) == check.id;
                latest().then(|| backend.check(&dirs, language, &text, latest))
            })
            .await;
            match result {
                Ok(report) => report.map(|report| Message::Checked(check, Ok(report))),
                Err(error) => Some(Message::Checked(
                    check,
                    Err(format!(
                        "Spell checker stopped: {error}. Restart Radar to retry."
                    )),
                )),
            }
        })
        .abortable();
        job.task = Some(handle.abort_on_drop());
        task.and_then(Task::done)
    }

    pub fn complete(&mut self, check: Check, result: Result<Report, String>) {
        let (job, marks) = match check.field {
            Some(field) => {
                let doc = self.document_mut(field);
                (&mut doc.job, Some(&mut doc.marks))
            }
            None => (&mut self.discovery, None),
        };
        if job.id() != check.id {
            return;
        }
        job.task = None;
        match result {
            Ok(report) => {
                if let Some(marks) = marks {
                    *marks = report.marks;
                }
                self.languages = Some(report.languages);
                self.unavailable = report.unavailable;
            }
            Err(error) => {
                if let Some(marks) = marks {
                    marks.clear();
                }
                self.unavailable = Some(error);
            }
        }
    }
}

fn snapshot(editor: &Content) -> String {
    editor.with_editor(|editor| {
        let mut text = String::new();
        for (i, line) in editor.buffer().lines.iter().enumerate() {
            if i > 0 {
                text.push('\n');
            }
            text.push_str(line.text());
        }
        text
    })
}

#[derive(Default)]
pub struct Recheck {
    pub local: Option<BeforeEdit>,
    pub typing: bool,
}

impl Recheck {
    pub fn local(before: BeforeEdit) -> Self {
        Self {
            local: Some(before),
            typing: false,
        }
    }

    pub fn for_edit(editor: &Content, edit: &Edit) -> Self {
        Self {
            local: Some(BeforeEdit::for_edit(editor, edit)),
            typing: matches!(edit, Edit::Insert(c)
                if matches!(c, '\'' | '’') || (!c.is_whitespace() && !c.is_ascii_punctuation())),
        }
    }
}

pub struct BeforeEdit {
    cursor: Cursor,
    lines: usize,
    replacement: Option<(usize, usize)>,
}

impl BeforeEdit {
    pub fn capture(editor: &Content) -> Self {
        Self {
            cursor: editor.cursor(),
            lines: editor.line_count(),
            replacement: None,
        }
    }

    pub fn for_edit(editor: &Content, edit: &Edit) -> Self {
        match edit {
            Edit::Insert(c) if !c.is_control() || *c == '\t' => {
                Self::replacement(editor, c.len_utf8())
            }
            Edit::Paste(text) => Self::replacement(editor, text.len()),
            Edit::Backspace | Edit::Delete => Self::replacement(editor, 0),
            _ => Self::capture(editor),
        }
    }

    pub fn replacement(editor: &Content, inserted: usize) -> Self {
        let mut before = Self::capture(editor);
        let len =
            editor.with_editor(|e| e.buffer().lines[before.cursor.position.line].text().len());
        before.replacement = Some((len, inserted));
        before
    }

    pub fn retain_untouched(self, marks: &mut Vec<Mark>, editor: &Content) {
        let caret = self.cursor.position.line;
        let anchor = self.cursor.selection.unwrap_or(self.cursor.position).line;
        let position = editor.cursor().position;
        let after = position.line;
        let new_lines = editor.line_count();
        let prefix = caret.min(anchor).min(after);
        let suffix = (self.lines - 1 - caret.max(anchor)).min(new_lines - 1 - after);
        let first = marks.partition_point(|m| m.line < prefix);
        let end = marks.partition_point(|m| m.line < self.lines - suffix);
        if first == end && new_lines == self.lines {
            return;
        }
        if let Some((old_len, inserted)) = self.replacement
            && new_lines == self.lines
            && caret == anchor
            && caret == after
        {
            editor.with_editor(|e| {
                let line = e.buffer().lines[after].text();
                let start = position.column - inserted;
                let old_end = old_len - (line.len() - position.column);
                if inserted == 0 && start == old_end {
                    return;
                }

                let left = crossing_word(line, start).start;
                let right = old_end + (crossing_word(line, position.column).end - position.column);
                let row = &mut marks[first..end];
                let keep = row.partition_point(|m| m.bytes.end <= left);
                let shift = row.partition_point(|m| m.bytes.start < right);
                for m in &mut row[shift..] {
                    m.bytes = (m.bytes.start - old_end + position.column)
                        ..(m.bytes.end - old_end + position.column);
                }
                marks.drain(first + keep..first + shift);
            });
            return;
        }
        marks.drain(first..end);
        if new_lines != self.lines {
            for mark in &mut marks[first..] {
                mark.line = mark.line + new_lines - self.lines;
            }
        }
    }
}

fn crossing_word(line: &str, at: usize) -> Range<usize> {
    let (left, right) = line.split_at(at);
    let token_char = |c: char| !c.is_whitespace();
    if left.ends_with(token_char) && right.starts_with(token_char) {
        let start = left.trim_end_matches(token_char).len();
        let end = line.len() - right.trim_start_matches(token_char).len();
        for (i, word) in line[start..end].split_word_bound_indices() {
            let span = start + i..start + i + word.len();
            if span.end > at {
                if span.start < at {
                    return span;
                }
                break;
            }
        }
    }
    at..at
}

#[derive(Default)]
struct Backend {
    paths: Option<BTreeMap<String, PathBuf>>,
    loaded: Option<(String, Result<spellbook::Dictionary, String>)>,
}

impl Backend {
    fn check(
        &mut self,
        dirs: &[PathBuf],
        language: Option<String>,
        text: &str,
        latest: impl Fn() -> bool,
    ) -> Report {
        let should_rediscover = self.paths.as_ref().is_none_or(|paths| {
            paths.is_empty()
                || language
                    .as_deref()
                    .is_some_and(|tag| !paths.contains_key(tag))
        });
        if should_rediscover {
            self.paths = Some(discover(dirs));
        }
        let paths = self.paths.as_ref().expect("dictionary paths discovered");
        let mut report = Report {
            languages: paths.keys().cloned().collect(),
            unavailable: None,
            marks: Vec::new(),
        };
        if let Some(language) = language {
            if self
                .loaded
                .as_ref()
                .is_none_or(|(tag, res)| tag != &language || res.is_err())
            {
                self.loaded = Some((language.clone(), load(paths, &language)));
            }
            match &self.loaded.as_ref().expect("selected dictionary loaded").1 {
                Ok(dictionary) if latest() => {
                    report.marks = check_words(text, latest, |word| {
                        dictionary.check(word)
                            || (word.contains('’') && dictionary.check(&word.replace('’', "'")))
                    });
                }
                Ok(_) => {}
                Err(error) => report.unavailable = Some(error.clone()),
            }
        }
        report
    }
}

fn discover(dirs: &[PathBuf]) -> BTreeMap<String, PathBuf> {
    let mut pairs = BTreeMap::new();
    for dir in dirs {
        let Ok(entries) = fs::read_dir(dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().is_some_and(|ext| ext == "aff")
                && path.is_file()
                && path.with_extension("dic").is_file()
                && let Some(language) = path.file_stem().and_then(|stem| stem.to_str())
            {
                pairs.entry(language.to_owned()).or_insert(path);
            }
        }
    }
    pairs
}

fn load(
    pairs: &BTreeMap<String, PathBuf>,
    language: &str,
) -> Result<spellbook::Dictionary, String> {
    let aff = pairs.get(language).ok_or_else(|| {
        format!("No dictionary for {language}. Select an installed language or install its dictionary and restart Radar.")
    })?;
    let read = |path: &Path| {
        fs::read_to_string(path).map_err(|error| {
            format!(
                "Cannot read {}: {error}. Install a UTF-8 dictionary pair and restart Radar.",
                path.display()
            )
        })
    };
    let rules = read(aff)?;
    let words = read(&aff.with_extension("dic"))?;
    spellbook::Dictionary::new(&rules, &words).map_err(|error| {
        format!(
            "Cannot load {language}: {error}. Replace the dictionary and restart Radar, or choose another language."
        )
    })
}

fn check_words(text: &str, latest: impl Fn() -> bool, correct: impl Fn(&str) -> bool) -> Vec<Mark> {
    let mut prose = text.as_bytes().to_vec();
    let blank = |bytes: &mut [u8]| {
        for byte in bytes {
            if !matches!(byte, b'\n' | b'\r') {
                *byte = b' ';
            }
        }
    };
    let mut copied = 0;
    let mut skip_until = 0;
    let options = Options::ENABLE_TABLES
        | Options::ENABLE_STRIKETHROUGH
        | Options::ENABLE_TASKLISTS
        | Options::ENABLE_DISPLAY_BLOCKS;
    for (event, range) in Parser::new_ext(text, options).into_offset_iter() {
        if !latest() {
            return Vec::new();
        }
        match event {
            Event::Start(
                Tag::CodeBlock(_)
                | Tag::Link {
                    link_type: LinkType::Autolink | LinkType::Email,
                    ..
                },
            ) => skip_until = range.end,
            Event::Text(value) if range.start >= skip_until && *value == text[range.clone()] => {
                blank(&mut prose[copied..range.start]);
                copied = range.end;
            }
            _ => {}
        }
    }
    blank(&mut prose[copied..]);
    let prose = std::str::from_utf8(&prose).expect("only full Markdown source ranges were masked");
    let mut marks = Vec::new();
    for (line, (bytes, _)) in LineIter::new(prose).enumerate() {
        let content = &prose[bytes.clone()];
        let mut start = 0;
        for tag in radar_core::file_tags::mention_ranges(&text[bytes], |at| {
            matches!(content.as_bytes()[at], b'@' | b'$')
        })
        .chain(std::iter::once(content.len()..content.len()))
        {
            let mut offset = start;
            for piece in content[start..tag.start].split_inclusive(char::is_whitespace) {
                if !latest() {
                    return Vec::new();
                }
                let token = piece.trim_end();
                for (at, word) in prose_words(token) {
                    if word.len() <= spellbook::MAX_WORD_LEN
                        && word.chars().any(char::is_alphabetic)
                        && !code_like(word)
                        && !correct(word)
                    {
                        let at = offset + at;
                        marks.push(Mark {
                            line,
                            bytes: at..at + word.len(),
                        });
                    }
                }
                offset += piece.len();
            }
            start = tag.end;
        }
    }
    marks
}

fn code_like(word: &str) -> bool {
    let mut letters = word.chars().filter(|c| c.is_alphabetic());
    let first = letters.next().expect("contains a letter");
    let mut seen_lower = first.is_lowercase();
    let mut all_upper = first.is_uppercase();
    let mut several = false;
    for c in letters {
        several = true;
        if seen_lower && c.is_uppercase() {
            return true;
        }
        seen_lower |= c.is_lowercase();
        all_upper &= c.is_uppercase();
    }
    (several && all_upper) || word.chars().any(|c| c.is_numeric() || c == '_')
}

fn prose_words(token: &str) -> impl Iterator<Item = (usize, &str)> {
    let mut offset = 0;
    token
        .split_inclusive([',', ';', '!', '(', ')', '[', ']', '{', '}', '"', '…'])
        .scan(false, move |url, piece| {
            let start = offset;
            offset += piece.len();
            *url |= piece.contains("://");
            let technical = *url
                || piece.contains(['/', '\\', '@'])
                || piece.contains("::")
                || piece.starts_with("--");
            Some(
                piece
                    .split_word_bound_indices()
                    .filter_map(move |(at, word)| {
                        (!technical && !word.contains('.')).then_some((start + at, word))
                    }),
            )
        })
        .flatten()
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) fn pair(dir: &Path, language: &str, words: &str) -> State {
        fs::write(dir.join(format!("{language}.aff")), "SET UTF-8\n").unwrap();
        fs::write(dir.join(format!("{language}.dic")), words).unwrap();
        State::with_dirs(vec![dir.to_owned()])
    }

    #[test]
    fn checks_unicode_prose_without_marking_code_links_paths_or_file_tags() {
        let text = "A misspëll café don't rock’n’roll. camelCase XML2 snake_case src/main.rs `fuzzz`\r\n\
                    ~~~rust\nmisst in fence\n~~~\r\
                    $$\n\\alpha + \\beta_{wrng}\n$$\n\
                    See https://example.test no@host.test @\"quoted file.rs\" @plain $review $\"My Workflow/check\" `x` finall.\n\
                    More misst @\"unfinished file";
        let marks = check_words(text, || true, |word| matches!(word, "A" | "See" | "More"));
        let lines: Vec<_> = LineIter::new(text).map(|(line, _)| &text[line]).collect();
        let marked: Vec<_> = marks
            .iter()
            .map(|mark| (mark.line, &lines[mark.line][mark.bytes.clone()]))
            .collect();
        assert_eq!(
            marked,
            [
                (0, "misspëll"),
                (0, "café"),
                (0, "don't"),
                (0, "rock’n’roll"),
                (7, "finall"),
                (8, "misst")
            ]
        );
    }

    #[test]
    fn checks_emphasis_link_labels_and_prose_next_to_technical_spans() {
        let text = r#"_mispëlt_ [wrng](guidde "titlle") oops...typo,src/file.rs @"path \"with\" _some_ words" finál"#;
        let marked: Vec<_> = check_words(text, || true, |_| false)
            .into_iter()
            .map(|m| &text[m.bytes])
            .collect();
        assert_eq!(marked, ["mispëlt", "wrng", "oops", "typo", "finál"]);
    }

    #[test]
    fn same_line_edits_keep_unaffected_underlines_before_recheck() {
        for (text, column, anchor, edit, expected) in [
            (
                "wrng,mispelt othr",
                7,
                None,
                Edit::Insert('界'),
                &["wrng", "othr"][..],
            ),
            ("wrng café othr", 4, None, Edit::Delete, &["othr"]),
            (
                "wrng café othr",
                7,
                None,
                Edit::Insert(' '),
                &["wrng", "othr"],
            ),
            ("wrng othr", 4, None, Edit::Insert(' '), &["wrng", "othr"]),
            (
                "wrng café othr",
                5,
                Some(10),
                Edit::Paste(Arc::new("ok".into())),
                &["wrng", "othr"],
            ),
        ] {
            let mut editor = Content::with_text(text);
            let mut marks = check_words(text, || true, |_| false);
            editor.move_to(Cursor {
                position: Position { line: 0, column },
                selection: anchor.map(|column| Position { line: 0, column }),
            });
            let before = BeforeEdit::for_edit(&editor, &edit);
            editor.perform(Action::Edit(edit));
            before.retain_untouched(&mut marks, &editor);
            let line = snapshot(&editor);
            let retained: Vec<_> = marks.iter().map(|m| &line[m.bytes.clone()]).collect();
            assert_eq!(retained, expected, "{text} -> {line}");
        }
    }

    #[test]
    fn local_edits_preserve_unaffected_marks_and_native_line_numbers() {
        let mut editor = Content::with_text("first\rsecond\nthird");
        let mut marks = check_words(&snapshot(&editor), || true, |_| false);
        let move_to = |editor: &mut Content, line, column| {
            editor.move_to(Cursor {
                position: Position { line, column },
                selection: None,
            });
        };
        move_to(&mut editor, 0, 5);
        let before = BeforeEdit::for_edit(&editor, &Edit::Enter);
        editor.perform(Action::Edit(Edit::Enter));
        before.retain_untouched(&mut marks, &editor);
        assert_eq!(snapshot(&editor), "first\n\nsecond\nthird");
        let rechecked = check_words(&snapshot(&editor), || true, |_| false);
        assert_eq!(marks, rechecked[1..]);
        assert_eq!((marks[0].line, marks[1].line), (2, 3));

        marks = rechecked;
        editor.move_to(Cursor {
            position: Position { line: 1, column: 0 },
            selection: Some(Position { line: 2, column: 3 }),
        });
        let before = BeforeEdit::for_edit(&editor, &Edit::Insert('x'));
        editor.perform(Action::Edit(Edit::Insert('x')));
        before.retain_untouched(&mut marks, &editor);
        assert_eq!(snapshot(&editor), "first\nxond\nthird");
        assert_eq!(
            marks,
            [
                Mark {
                    line: 0,
                    bytes: 0..5
                },
                Mark {
                    line: 2,
                    bytes: 0..5
                }
            ]
        );
    }

    #[test]
    fn missing_dictionary_does_not_fallback_and_retry_sees_a_new_pair() {
        let dir = tempfile::tempdir().unwrap();
        pair(dir.path(), "en_US", "1\nhello\n");
        fs::write(dir.path().join("fr_FR.aff"), "SET UTF-8\n").unwrap();
        let dirs = [dir.path().to_owned()];
        let mut backend = Backend::default();
        let missing = backend.check(&dirs, Some("fr_FR".into()), "bonjour", || true);
        assert_eq!(missing.languages, ["en_US"]);
        assert!(missing.marks.is_empty());
        assert!(missing.unavailable.unwrap().contains("fr_FR"));

        pair(dir.path(), "fr_FR", "1\nbonjour\n");
        let updated = backend.check(&dirs, Some("fr_FR".into()), "bonjour hello", || true);
        assert_eq!(updated.languages, ["en_US", "fr_FR"]);
        assert!(updated.unavailable.is_none());
        assert_eq!(
            updated.marks,
            [Mark {
                line: 0,
                bytes: 8..13
            }]
        );
    }

    #[test]
    fn curly_apostrophe_falls_back_to_ascii_apostrophe_in_dictionary() {
        let dir = tempfile::tempdir().unwrap();
        pair(dir.path(), "en_US", "2\nWorking\ndon't\n");
        let text = "Working don’t can’t mispelledd.";
        let result =
            Backend::default().check(&[dir.path().to_owned()], Some("en_US".into()), text, || {
                true
            });
        assert_eq!(result.unavailable, None);
        let marked: Vec<_> = result
            .marks
            .iter()
            .map(|m| &text[m.bytes.clone()])
            .collect();
        assert_eq!(marked, ["can’t", "mispelledd"]);
    }

    #[tokio::test]
    async fn late_results_cannot_replace_the_current_document_or_dictionary() {
        async fn checked(task: Task<Message>) -> (Check, Report) {
            use iced::futures::StreamExt as _;
            let mut stream = iced_runtime::task::into_stream(task).unwrap();
            let Some(iced_runtime::Action::Output(Message::Checked(check, Ok(report)))) =
                stream.next().await
            else {
                panic!("expected a completed check");
            };
            (check, report)
        }

        let dir = tempfile::tempdir().unwrap();
        let mut state = pair(dir.path(), "en_US", "1\nhello\n");
        let text = snapshot(&Content::with_text("hello mispelledd"));
        let revision = state.draft.revision();
        let (check, report) =
            checked(state.check(Some((revision, text)), Some("en_US".into()))).await;
        assert_eq!(
            report.marks,
            [Mark {
                line: 0,
                bytes: 6..16
            }]
        );
        state.draft.clear();
        state.complete(check, Ok(report));
        assert!(state.draft.marks.is_empty());
        assert!(state.languages.is_none());

        let (old, missing) = checked(state.check(None, Some("fr_FR".into()))).await;
        assert!(missing.unavailable.is_some());
        state.settings_changed();
        let (new, loaded) = checked(state.check(None, Some("en_US".into()))).await;
        state.complete(new, Ok(loaded));
        state.complete(old, Ok(missing));
        assert!(state.unavailable.is_none());
    }
}
