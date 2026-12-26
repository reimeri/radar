use super::*;
use serde::de::DeserializeOwned;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ForkOrigin {
    pub family: String,
    pub parent: String,
    pub entry: String,
    pub excerpt: String,
    pub inherited: usize,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct Points {
    records: im::OrdMap<usize, Arc<Point>>,
}
impl PartialEq for Points {
    fn eq(&self, other: &Self) -> bool {
        self.records == other.records
            || (self.records.len() == other.records.len()
                && self.records.iter().all(|(i, p)| {
                    other.records.get(i).is_some_and(|other_point| {
                        Arc::ptr_eq(p, other_point)
                            || p == other_point
                            || (p.context == other_point.context
                                && matches!(
                                    (self.histories_at(*i), other.histories_at(*i)),
                                    (Ok(a), Ok(b)) if a == b
                                ))
                    })
                }))
    }
}
#[derive(Debug, PartialEq)]
struct Point {
    history: PointHistory,
    context: ContextState,
}
#[derive(Debug, PartialEq)]
enum PointHistory {
    Live(Histories),
    Stored(StoredDelta),
}
#[derive(Debug, PartialEq)]
struct Source {
    root: PathBuf,
    session: String,
}
#[derive(Debug)]
struct StoredDelta {
    source: Arc<Source>,
    decoded: std::sync::OnceLock<Histories>,
}
impl PartialEq for StoredDelta {
    fn eq(&self, other: &Self) -> bool {
        self.source == other.source
    }
}
impl PointHistory {
    fn decoded(&self) -> Option<&Histories> {
        match self {
            Self::Live(histories) => Some(histories),
            Self::Stored(delta) => delta.decoded.get(),
        }
    }
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct ContextState {
    effort_baseline: Option<EffortBaseline>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    unanswered_submissions: Vec<String>,
    account: Option<String>,
    #[serde(default)]
    reported_drops: ReportedDrops,
    input_tokens: u64,
    #[serde(default)]
    output_tokens: u64,
    #[serde(default)]
    input_len: Option<usize>,
}

impl Points {
    fn histories_at(&self, index: usize) -> Result<&Histories> {
        let delta = match &self.records[&index].history {
            PointHistory::Live(histories) => return Ok(histories),
            PointHistory::Stored(delta) => delta,
        };
        if let Some(ready) = delta.decoded.get() {
            return Ok(ready);
        }
        let previous = self
            .records
            .range(..index)
            .rev()
            .find_map(|(i, p)| Some((i + 1, p.history.decoded()?)));
        let start = previous.map_or(0, |(start, _)| start);
        let mut histories = previous.map(|(_, h)| h);
        let db = Store::open_reader(&delta.source.root)?;
        let mut stmt = db.prepare(
            "SELECT position,entries,input FROM fork_points
             WHERE session=?1 AND position BETWEEN ?2 AND ?3 ORDER BY position",
        )?;
        let mut rows = stmt.query(params![delta.source.session, start, index])?;
        for (i, p) in self.records.range(start..=index) {
            let row = rows
                .next()?
                .with_context(|| format!("Missing fork checkpoint {i}"))?;
            anyhow::ensure!(row.get::<_, usize>(0)? == *i, "Missing fork checkpoint {i}");
            let PointHistory::Stored(delta) = &p.history else {
                unreachable!("started after the last decoded checkpoint")
            };
            let (mut entries, mut input) = histories.cloned().unwrap_or_default();
            restore(&mut entries, row.get_ref(1)?.as_str()?)
                .with_context(|| format!("Invalid transcript at fork checkpoint {i}"))?;
            restore(&mut input, row.get_ref(2)?.as_str()?)
                .with_context(|| format!("Invalid provider input at fork checkpoint {i}"))?;
            anyhow::ensure!(entries.len() == *i, "Invalid fork boundary");
            histories = Some(delta.decoded.get_or_init(|| (entries, input)));
        }
        Ok(histories.expect("requested fork point exists"))
    }
}

impl Session {
    pub fn can_fork(&self, index: usize) -> bool {
        self.points.records.contains_key(&index)
    }
    pub(crate) fn checkpoint(&mut self) {
        self.points
            .records
            .insert(self.entries.len(), Arc::new(self.fork_point()));
    }

    fn fork_point(&self) -> Point {
        let mut boundary = self.clone();
        boundary.consume_pending();
        let input_len = boundary.input.len();
        Point {
            history: PointHistory::Live((boundary.entries, boundary.input)),
            context: ContextState {
                effort_baseline: boundary.effort_baseline,
                unanswered_submissions: boundary.unanswered_submissions,
                account: boundary.context_account,
                reported_drops: boundary.reported_drops,
                input_tokens: self.usage.input,
                output_tokens: self.usage.output,
                input_len: Some(input_len),
            },
        }
    }

    pub(crate) fn fork(&self, entry: &str, settings: &Settings) -> Result<Self> {
        let index = self
            .entries
            .index_of(entry)
            .context("Message no longer exists")?;
        let point = self
            .points
            .records
            .get(&index)
            .context("No exact checkpoint exists for this message")?;
        let selected = &self.entries[index];
        let EntryKind::User {
            tagged_files,
            attachments,
            ..
        } = &selected.kind
        else {
            bail!("Only user messages can be forked");
        };
        let excerpt: String =
            title_excerpt(&selected.text, 64).unwrap_or_else(|| "Attachment message".into());
        let mut fork = Session::new(self.project.clone(), settings);
        fork.origin = Some(ForkOrigin {
            family: self.origin.as_ref().map_or(&self.id, |o| &o.family).clone(),
            parent: self.id.clone(),
            entry: entry.to_owned(),
            excerpt: excerpt.clone(),
            inherited: index,
        });
        fork.title = format!("Fork · {excerpt}");
        fork.model.clone_from(&self.model);
        fork.effort.clone_from(&self.effort);
        fork.fast = self.fast;
        (fork.entries, fork.input) = self.points.histories_at(index)?.clone();
        fork.effort_baseline
            .clone_from(&point.context.effort_baseline);
        fork.unanswered_submissions
            .clone_from(&point.context.unanswered_submissions);
        fork.context_account.clone_from(&point.context.account);
        fork.reported_drops
            .clone_from(&point.context.reported_drops);
        fork.usage.input = point.context.input_tokens;
        fork.usage.output = point.context.output_tokens;
        fork.points.records = self
            .points
            .records
            .range(..index)
            .map(|(i, p)| (*i, p.clone()))
            .collect();
        fork.reconcile_model(settings);
        fork.draft = Arc::new(SessionDraft {
            text: selected.text.clone(),
            collapsed_pastes: Vec::new(),
            attachments: attachments.clone(),
            tagged_files: tagged_files.as_slice().into(),
        });
        Ok(fork)
    }
}

#[derive(Serialize, Deserialize)]
struct Delta<T> {
    len: usize,
    rows: Vec<(usize, T)>,
}
fn delta<'a, T: Record>(prev: &'a History<T>, next: &'a History<T>) -> Delta<&'a T> {
    Delta {
        len: next.len(),
        rows: prev
            .changes(next)
            .filter_map(|(i, v)| v.map(|v| (i, v)))
            .collect(),
    }
}
fn restore<T: Record + DeserializeOwned>(rows: &mut History<T>, json: &str) -> Result<()> {
    let delta: Delta<T> = serde_json::from_str(json)?;
    rows.truncate(delta.len);
    for (i, v) in delta.rows {
        if i == rows.len() {
            rows.push(v);
        } else {
            anyhow::ensure!(
                i < rows.len() && v.id() == rows[i].id(),
                "Invalid fork history position or identity"
            );
            rows[i] = v;
        }
    }
    anyhow::ensure!(rows.len() == delta.len, "Incomplete fork history");
    Ok(())
}

fn tracked_delta<'a, T: Record>(
    db: &Connection,
    session: &str,
    history: &str,
    prefix: usize,
    saved: &History<T>,
    boundary: &'a History<T>,
) -> Result<Delta<&'a T>> {
    let len = boundary.len();
    let prefix = prefix.min(len);
    let mut stmt = db.prepare_cached(
        "SELECT position FROM fork_changes WHERE session=?1 AND history=?2 AND position < ?3",
    )?;
    let mut edits = stmt
        .query_map(params![session, history, prefix], |r| r.get::<_, usize>(0))?
        .collect::<rusqlite::Result<BTreeSet<_>>>()?;
    for (i, _) in saved.changes(boundary) {
        if i < prefix {
            edits.insert(i);
        }
    }
    Ok(Delta {
        len,
        rows: edits
            .into_iter()
            .chain(prefix..len)
            .map(|i| (i, &boundary[i]))
            .collect(),
    })
}

pub(super) struct Prepared<'a> {
    replace: bool,
    parent_media: Option<&'a str>,
    discard: Option<usize>,
    reused: bool,
    points: Vec<(i64, String, String, String)>,
    edits: Vec<(&'static str, usize)>,
}

fn encode_deltas(
    store: &Store,
    before: Option<&Session>,
    points: &Points,
    previous: Option<(&usize, &Arc<Point>)>,
    current: &Histories,
) -> Result<(String, String)> {
    let empty = Histories::default();
    let (entries, input) = if let (Some(saved), Some((&len, prev))) = (before, previous)
        && matches!(prev.history, PointHistory::Stored(_))
        && let Some(input_len) = prev.context.input_len
    {
        let db = store.read_connection()?;
        (
            tracked_delta(&db, &saved.id, "entries", len, &saved.entries, &current.0)?,
            tracked_delta(
                &db,
                &saved.id,
                "context",
                input_len,
                &saved.input,
                &current.1,
            )?,
        )
    } else {
        let base = match previous {
            Some((i, _)) => points.histories_at(*i)?,
            None => &empty,
        };
        (delta(&base.0, &current.0), delta(&base.1, &current.1))
    };
    Ok((
        serde_json::to_string(&entries)?,
        serde_json::to_string(&input)?,
    ))
}

impl Store {
    pub(crate) fn stage_fork(&self, saved: &Session) -> Result<()> {
        if saved.has_pending_input() {
            return Ok(());
        }
        let point = saved.fork_point();
        let state = serde_json::to_string(&point.context)?;
        let (entries, input) = encode_deltas(
            self,
            Some(saved),
            &saved.points,
            saved.points.records.iter().next_back(),
            point.history.decoded().expect("live checkpoint"),
        )?;
        self.writer(Priority::Background).execute(
            "INSERT OR REPLACE INTO fork_points VALUES (?1,?2,?3,?4,?5)",
            params![saved.id, saved.entries.len(), state, entries, input],
        )?;
        Ok(())
    }
}

pub(super) fn prepare<'a>(
    store: &Store,
    before: Option<&Session>,
    next: &'a Session,
    entries: &PreparedHistory,
    context: &PreparedHistory,
) -> Result<Prepared<'a>> {
    let records = &next.points.records;
    let mut previous = before.and_then(|s| s.points.records.iter().next_back());
    let start = previous.map_or(0, |(i, _)| i + 1);
    if before.is_none()
        && let Some((last, _)) = records
            .iter()
            .rev()
            .find(|(_, p)| matches!(p.history, PointHistory::Stored(_)))
    {
        next.points.histories_at(*last)?;
    }
    let mut points = Vec::new();
    let mut reused = false;
    for (index, p) in records.range(start..) {
        let current = p.history.decoded().expect("resolved checkpoint");
        let state = serde_json::to_string(&p.context)?;
        if let Some(saved) = before
            && *index == saved.entries.len()
            && current.0.ptr_eq(&saved.entries)
            && current.1.ptr_eq(&saved.input)
            && store.read_connection()?.query_row(
                "SELECT EXISTS(SELECT 1 FROM fork_points WHERE session=?1 AND position=?2 AND state=?3)",
                params![saved.id, index, state],
                |row| row.get::<_, bool>(0),
            )?
        {
            reused = true;
            previous = Some((index, p));
            continue;
        }
        let (entries, input) = encode_deltas(store, before, &next.points, previous, current)?;
        points.push((*index as i64, state, entries, input));
        previous = Some((index, p));
    }

    let mut edits = Vec::new();
    if let Some((position, latest)) = records.get_max()
        && let Some(input_len) = latest.context.input_len
    {
        let input_len = input_len.min(next.input.len());
        let mut mark = |name, i, len| {
            if i < len {
                edits.push((name, i));
            }
        };
        if points.is_empty() && !reused {
            for &(i, _) in &entries.changes {
                mark("entries", i, *position);
            }
            for &(i, _) in &context.changes {
                mark("context", i, input_len);
            }
        } else {
            let (entries, input) = latest.history.decoded().expect("new checkpoint");
            for (i, _) in entries.changes(&next.entries) {
                mark("entries", i, *position);
            }
            for (i, _) in input.changes(&next.input) {
                mark("context", i, input_len);
            }
        }
    }
    Ok(Prepared {
        replace: before.is_none(),
        discard: before
            .filter(|_| !reused && (!entries.changes.is_empty() || !context.changes.is_empty()))
            .map(|s| s.entries.len()),
        reused,
        parent_media: before
            .is_none()
            .then(|| next.origin.as_ref().map(|o| o.parent.as_str()))
            .flatten(),
        points,
        edits,
    })
}

pub(super) fn write(db: &Connection, session_id: &str, prepared: &Prepared<'_>) -> Result<()> {
    if prepared.replace {
        if let Some(parent) = prepared.parent_media {
            db.execute(
                "INSERT OR IGNORE INTO fork_media SELECT ?1,owner FROM fork_media WHERE session=?2",
                params![session_id, parent],
            )?;
            db.execute(
                "INSERT OR IGNORE INTO fork_media VALUES (?1,?2)",
                params![session_id, parent],
            )?;
        }
        db.execute("DELETE FROM fork_points WHERE session=?1", [session_id])?;
    } else if let Some(position) = prepared.discard {
        db.prepare_cached("DELETE FROM fork_points WHERE session=?1 AND position=?2")?
            .execute(params![session_id, position])?;
    }
    if prepared.replace || prepared.reused || !prepared.points.is_empty() {
        db.execute("DELETE FROM fork_changes WHERE session=?1", [session_id])?;
    }
    if !prepared.edits.is_empty() {
        let mut mark = db.prepare_cached("INSERT OR IGNORE INTO fork_changes VALUES (?1,?2,?3)")?;
        for (history, position) in &prepared.edits {
            mark.execute(params![session_id, history, position])?;
        }
    }
    if prepared.points.is_empty() {
        return Ok(());
    }
    let mut insert = db.prepare_cached("INSERT INTO fork_points VALUES (?1,?2,?3,?4,?5)")?;
    for (position, state, entries, input) in &prepared.points {
        insert.execute(params![session_id, position, state, entries, input])?;
    }
    Ok(())
}
pub(super) fn load(db: &Connection, root: &Path, s: &mut Session) -> Result<()> {
    let source = Arc::new(Source {
        root: root.to_owned(),
        session: s.id.clone(),
    });
    let mut stmt =
        db.prepare("SELECT position,state FROM fork_points WHERE session=?1 ORDER BY position")?;
    let mut rows = stmt.query([&s.id])?;
    while let Some(row) = rows.next()? {
        let index = usize::try_from(row.get::<_, i64>(0)?)?;
        if index == s.entries.len() {
            continue;
        }
        anyhow::ensure!(
            index < s.entries.len() && matches!(s.entries[index].kind, EntryKind::User { .. }),
            "Invalid fork boundary"
        );
        s.points.records.insert(
            index,
            Arc::new(Point {
                history: PointHistory::Stored(StoredDelta {
                    source: source.clone(),
                    decoded: Default::default(),
                }),
                context: serde_json::from_str(&row.get::<_, String>(1)?)?,
            }),
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn prepared_boundary_survives_reload_but_not_late_history_edits() -> Result<()> {
        let root = tempfile::tempdir()?;
        let settings = Settings::default();
        let db = Store::open(root.path().into())?;
        let mut session = Session::new(root.path().into(), &settings);
        session.checkpoint();
        session.accept_submission("first".into(), "start".into(), false);
        session.consume_pending();
        session
            .entries
            .push(Entry::new(EntryKind::Notice, "running"));
        db.save_session(&session)?;
        for (id, status) in [("second", "running"), ("third", "finished")] {
            let saved = db.load_session(&session.id)?;
            db.stage_fork(&saved)?;
            let mut next = db.load_session(&session.id)?;
            assert!(!next.can_fork(next.entries.len()));
            if id == "third" {
                next.entries[1].text = status.into();
                next.input[0] = json!({"role":"user","content":"revised"});
            }
            next.set_draft("editing".into());
            db.save_changes(Some(&saved), &next)?;
            let before = db.load_session(&session.id)?;
            next = before.clone();
            next.checkpoint();
            next.accept_submission(id.into(), "continue".into(), false);
            next.consume_pending();
            db.save_changes(Some(&before), &next)?;
            let reopened = db.load_session(&session.id)?;
            let fork = reopened.fork(id, &settings)?;
            assert_eq!(fork.entries[1].text, status);
            assert_eq!(fork.input, before.input);
        }
        let reopened = db.load_session(&session.id)?;
        assert_eq!(
            reopened.fork("second", &settings)?.entries[1].text,
            "running"
        );
        Ok(())
    }

    #[test]
    fn resumed_checkpoint_includes_pending_input_after_compaction() -> Result<()> {
        let root = tempfile::tempdir()?;
        let db = Store::open(root.path().into())?;
        let settings = Settings::default();
        let mut session = Session::new(root.path().into(), &settings);
        for text in ["old", "superseded", "replaced"] {
            session.input.push(json!({"role":"user","content":text}));
        }
        session.checkpoint();
        session.accept_submission("first".into(), "start".into(), false);
        db.save_session(&session)?;

        let mut compacted = session.clone();
        compacted.consume_pending();
        let summary = json!({"type":"compaction","encrypted_content":"summary"});
        compacted.input = vec![summary.clone()].into();
        db.save_changes(Some(&session), &compacted)?;
        let mut pending = compacted.clone();
        pending.subagent_notices.push("result".into());
        pending.accept_submission("steer".into(), "follow up".into(), true);
        db.save_changes(Some(&compacted), &pending)?;

        let saved = db.load_session(&session.id)?;
        let mut next = saved.clone();
        next.checkpoint();
        next.accept_submission("second".into(), "new prompt".into(), false);
        db.save_changes(Some(&saved), &next)?;
        let reopened = db.load_session(&session.id)?;
        assert_eq!(reopened.pending_submissions, ["steer", "second"]);
        assert_eq!(reopened.subagent_notices, ["result"]);
        let fork = reopened.fork("second", &settings)?;
        assert_eq!(fork.input.len(), 3);
        assert_eq!(fork.input[0], summary);
        assert_eq!(fork.input[1], json!({"role":"user","content":"result"}));
        assert_eq!(
            fork.input[2],
            json!({"type":"message","role":"user","content":"follow up"})
        );
        assert!(matches!(
            fork.entries[1].kind,
            EntryKind::User {
                steering: false,
                ..
            }
        ));
        Ok(())
    }

    #[test]
    fn forks_reopen_at_exact_boundaries_after_rewrites_and_parent_deletion() -> Result<()> {
        let root = tempfile::tempdir()?;
        let settings = Settings::default();
        let mut source = Session::new(root.path().into(), &settings);
        let before = json!({"type":"custom_tool_call_output","call_id":"r","output":"before"});
        let compact = json!({"type":"compaction","encrypted_content":"prior account"});
        let message: UserMessage = "Try @notes.txt".into();
        fs::write(root.path().join("notes.txt"), "old bytes")?;
        let files =
            crate::file_tags::capture(root.path(), &root.path().join("files"), &message.text)?;
        {
            let db = Store::open(root.path().into())?;
            source.entries.push(Entry::new(
                EntryKind::Reply { final_at: None },
                "Prior response",
            ));
            source
                .input
                .push(json!({"role":"assistant","content":"Prior response"}));
            source.input.push(before.clone());
            source
                .entries
                .push(Entry::new(EntryKind::Notice, "original tool status"));
            source.checkpoint();
            source.accept_submission(
                "first".into(),
                UserMessage {
                    tagged_files: files.clone(),
                    ..message
                },
                false,
            );
            db.save_session(&source)?;
            let reopened = db.load_session(&source.id)?;
            assert_eq!(source, reopened);
            source = db.load_session(&source.id)?;
            let saved = source.clone();
            source.consume_pending();
            source.accept_submission("steer".into(), "steer".into(), true);
            source.consume_pending();
            source.entries[1].text = "updated tool status".into();
            source.input = vec![compact.clone()].into();
            source.context_account = Some("prior".into());
            db.save_changes(Some(&saved), &source)?;
            source = db.load_session(&source.id)?;
            let saved = source.clone();
            source.entries[0].text = "revised response".into();
            source.record_reasoning_drops(&[ReasoningDrop {
                id: Some("rs_seen".into()),
                reason: None,
            }]);
            source.usage.input = 3_120;
            source.usage.output = 184;
            source.checkpoint();
            source.accept_submission("second".into(), "different".into(), false);
            source.consume_pending();
            source.input = vec![json!({"content":"future"})].into();
            source.usage.output = 73;
            source.checkpoint();
            source.accept_submission("third".into(), "latest".into(), false);
            source.consume_pending();
            db.save_changes(Some(&saved), &source)?;
        }
        let db = Store::open(root.path().into())?;
        let branch = source.fork("third", &settings)?;
        db.save_session(&branch)?;
        let source = db.load_session(&source.id)?;
        assert!(source.fork(&source.entries[0].id, &settings).is_err());
        assert!(source.fork("steer", &settings).is_err());
        assert_eq!(source.fork("first", &settings)?.input[1], before);
        let restored = db.load_session(&source.id)?.fork("third", &settings)?;
        assert_eq!(restored.entries, branch.entries);
        assert_eq!(restored.input, branch.input);
        assert!(
            db.delete_sessions(&[source.id.clone()].into(), None)?
                .is_empty()
        );
        assert!(source.fork("second", &settings).is_err());
        assert_eq!(source.fork("first", &settings)?.input[1], before);
        let branch = db.load_session(&branch.id)?;
        let fork = branch.fork("second", &settings)?;
        db.save_session(&fork)?;
        assert!(
            db.delete_sessions(&[branch.id.clone()].into(), None)?
                .is_empty()
        );
        let mut fork = db.load_session(&fork.id)?;
        assert_eq!(fork.usage.last_response_tokens(), 3_304);
        assert_eq!(fork.input.len(), 1);
        assert_eq!(fork.input[0], compact);
        assert_eq!(fork.context_account.as_deref(), Some("prior"));
        assert_eq!(fork.entries[0].text, "revised response");
        assert_eq!(fork.entries[1].text, "updated tool status");
        assert!(fork.entries.by_id("second").is_none());
        assert!(fork.pending_submissions.is_empty() && !fork.interrupted);
        assert_eq!(fork.draft.text, "different");
        let report = [ReasoningDrop {
            id: Some("rs_seen".into()),
            reason: None,
        }];
        let size = fork.entries.len();
        fork.record_reasoning_drops(&report);
        assert_eq!(fork.entries.len(), size);
        let mut nested = fork.fork("first", &settings)?;
        nested.record_reasoning_drops(&report);
        assert!(matches!(
            &nested.entries.iter().last().unwrap().kind,
            EntryKind::ReasoningDrops { items } if items.as_slice() == report.as_slice()
        ));
        assert_eq!(nested.origin.as_ref().unwrap().family, source.id);
        assert_eq!(nested.input.len(), 2);
        assert_eq!(nested.input[1], before);
        assert_eq!(nested.entries[1].text, "original tool status");
        assert_eq!(nested.draft.text, "Try @notes.txt");
        assert_eq!(nested.draft.tagged_files.as_ref(), files);
        nested.set_draft("Revise @notes.txt".into());
        db.save_session(&nested)?;
        let saved = db.load_session(&nested.id)?;
        assert_eq!(saved.draft.text, "Revise @notes.txt");
        assert_eq!(saved.draft.tagged_files.as_ref(), files);
        assert!(
            db.delete_sessions(&[fork.id.clone()].into(), None)?
                .is_empty()
        );
        let unused: std::collections::HashSet<_> = db
            .delete_sessions(&[nested.id.clone()].into(), None)?
            .into_iter()
            .collect();
        assert_eq!(unused, [source.id, branch.id, fork.id, nested.id].into());
        Ok(())
    }
}
