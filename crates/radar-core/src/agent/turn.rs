use super::*;

fn retained_user_history(snapshot: &Session) -> Vec<Value> {
    let mut recent_bytes = 16 * 1024;
    let mut recent_messages = 8;
    let mut active = true;
    let mut history = Vec::new();
    for entry in snapshot.entries.iter().rev() {
        match entry.kind {
            EntryKind::Reply { final_at: Some(_) } => active = false,
            EntryKind::User { .. } if snapshot.unanswered_submissions.contains(&entry.id) => {}
            EntryKind::User { .. } if active => history.push(entry.user_input()),
            EntryKind::User { .. } if !entry.text.is_empty() => {
                if recent_messages == 0 || entry.text.len() > recent_bytes {
                    break;
                }
                recent_bytes -= entry.text.len();
                recent_messages -= 1;
                history.push(json!({"type":"message","role":"user","content":entry.text}));
            }
            _ => {}
        }
    }
    history.reverse();
    history
}

fn reference_retained_attachments(session: &mut Session) -> bool {
    let mut changed = false;
    for i in 0..session.input.len() {
        let item = &mut session.input[i];
        if item["type"] == "compaction" {
            break;
        }
        let Some(parts) = item["content"].as_array_mut() else {
            continue;
        };
        for part in parts {
            match crate::history::item_type(part) {
                Some("radar_file") if part["file"]["inline"].is_string() => {
                    part["file"]["inline"] = Value::Null;
                }
                Some("radar_media") => {
                    let media = &part["media"];
                    let path = media["path"].as_str().expect("saved media path");
                    *part = json!({"type":"input_text", "text":format!(
                        "Complete media snapshot ({} bytes): {path}", media["bytes"]
                    )});
                }
                _ => continue,
            }
            changed = true;
        }
    }
    changed
}

impl Harness {
    pub fn start(self: &Arc<Self>, id: &str, settings: Settings) -> Result<()> {
        crate::send_trace::phase("lifecycle lock");
        let (_library, family) = self.admit(id);
        let mut coordinator = family.lock().expect("family lifecycle");
        let conversation = self.load(id)?;
        anyhow::ensure!(
            conversation.session().child.is_none(),
            "Start child assignments through their parent"
        );
        self.start_inner(conversation, settings)?;
        coordinator.parent_stopped = false;
        Ok(())
    }

    pub(super) fn start_inner(
        self: &Arc<Self>,
        conversation: Arc<Conversation>,
        settings: Settings,
    ) -> Result<()> {
        crate::send_trace::phase("turn start");
        if let Some(turn) = conversation.start(settings)? {
            self.launch_turn(conversation, turn);
        }
        Ok(())
    }

    fn launch_turn(self: &Arc<Self>, conversation: Arc<Conversation>, turn: conversation::Turn) {
        self.dismiss_prediction(&conversation.id);
        let conversation::Turn {
            generation,
            settings,
            cancel,
            after_stop,
            child,
        } = turn;
        let harness = self.clone();
        let activity = conversation.activity_guard(generation);
        self.runtime
            .as_ref()
            .expect("live runtime")
            .spawn(async move {
                if after_stop {
                    tokio::select! {
                        _ = conversation.code.settle_stopped_calls() => {}
                        _ = cancel.cancelled() => {}
                    }
                }
                let mut recovery = execution::Recovery::default();
                let mut routing = crate::provider::TurnRouting::default();
                loop {
                    let submission = conversation.submissions();
                    let result = futures_util::FutureExt::catch_unwind(
                        std::panic::AssertUnwindSafe(harness.run(
                            &conversation,
                            &settings,
                            &cancel,
                            &mut recovery,
                            &mut routing,
                        )),
                    )
                    .await
                    .unwrap_or_else(|_| {
                        Err(anyhow::anyhow!(
                            "Turn worker panicked. Inspect tool results before retrying."
                        ))
                    });
                    if result.is_err() || cancel.is_cancelled() {
                        harness.provider.discard_continuation(&conversation.id);
                        recovery.stopped(&conversation, cancel.is_cancelled());
                    }
                    let c = conversation.clone();
                    let h = harness.clone();
                    let finished = tokio::task::spawn_blocking(move || {
                        let mut writer = c.writer(Priority::Background);
                        let Some((result, cancelled)) = c.prepare_finish(result, submission) else {
                            return false;
                        };
                        if child {
                            h.finish_assignment(&c, writer, result, cancelled);
                        } else {
                            if let Err(error) = writer.finish_parent() {
                                c.checkpoint_failed(&error);
                            }
                            drop(writer);
                            let (_library, family) = h.admit(&c.id);
                            let _coordinator = family.lock().expect("family lifecycle");
                            if let Some(next) = c.finish_parent(&h) {
                                h.launch_turn(c, next);
                            }
                        }
                        true
                    })
                    .await
                    .expect("turn checkpoint worker");
                    if finished {
                        break;
                    }
                }
                scopeguard::ScopeGuard::into_inner(activity);
            });
    }

    pub fn compact(self: &Arc<Self>, id: &str, settings: &Settings) -> Result<()> {
        let (_library, family) = self.admit(id);
        let _coordinator = family.lock().expect("family lifecycle");
        let conversation = self.load(id)?;
        anyhow::ensure!(
            !conversation.is_executing() && self.active_children(id) == 0,
            "Wait for session activity to finish before compacting"
        );
        let (generation, cancel) = conversation.begin_compaction(settings)?;
        self.dismiss_prediction(id);
        let harness = self.clone();
        let runtime = self.runtime.as_ref().expect("live runtime");
        let activity = conversation.activity_guard(generation);
        runtime.spawn(async move {
            let result = async {
                let instructions = harness.prepare_context(&conversation, &cancel).await?;
                let mut snapshot = conversation.snapshot();
                snapshot.persistent_deadline = None;
                harness
                    .compact_context(&conversation, &snapshot, &instructions, None, &cancel)
                    .await
            }
            .await;
            let mut status = ConversationStatus::Ready;
            if let Err(error) = result {
                status = conversation.compaction_failed(&error);
                if let Err(error) = conversation.save_async().await {
                    conversation.edit(|s| {
                        s.entries.push(Entry::new(
                            EntryKind::Notice,
                            format!("Could not save session: {error:#}. Keep Radar open, fix storage, and retry saving."),
                        ));
                    });
                    status = ConversationStatus::NeedsAttention;
                }
            }
            conversation.end_compaction(status);
            scopeguard::ScopeGuard::into_inner(activity);
        });
        Ok(())
    }

    async fn prepare_context(
        &self,
        conversation: &Arc<Conversation>,
        cancel: &CancellationToken,
    ) -> Result<String> {
        let credentials = self.auth.token(None).await?;
        let account = credentials.account_id.or(credentials.email);
        let workspace = conversation.edit(|s| {
            if s.context_account != account && s.context_account.is_some() {
                s.consume_pending();
                s.input = plaintext_context(s).into();
                s.reported_drops = Default::default();
                s.effort_baseline = None;
                s.usage.reset_context();
                s.entries.push(Entry::new(
                    EntryKind::Notice,
                    "Account changed. Context rebuilt from chat history.",
                ));
            }
            s.context_account = account;
            s.project.clone()
        });
        conversation.save_async().await?;
        let home = self.home.clone();
        let (project_guidance, catalog) = tokio::select! {
            _ = cancel.cancelled() => bail!("Turn cancelled"),
            result = tokio::task::spawn_blocking(move || -> Result<_> {
                Ok((
                    crate::project_guidance::read(&workspace)?,
                    crate::skills::discover_with_home(&workspace, home.as_deref())?.developer_text(),
                ))
            }) => result.context("Project context worker")??,
        };
        Ok(conversation.edit(|s| {
            s.prepare_effort();
            if s.effort != crate::models::PERSISTENT {
                crate::project_guidance::Fragment::Clock.apply(&mut s.input, None);
            }
            crate::project_guidance::Fragment::Skills.apply(&mut s.input, catalog.as_deref());
            crate::project_guidance::Fragment::Project
                .apply(&mut s.input, project_guidance.as_deref());
            Self::instructions(s)
        }))
    }

    pub(super) fn instructions(session: &Session) -> String {
        let mut instructions = format!(
            "You are Codex, a coding agent sharing the user's workspace: {}.\n",
            session.project.display()
        );
        if let Some(child) = &session.child {
            instructions.push_str(child.profile.instructions());
        } else {
            instructions.push_str(
                "Follow the user's goal and corrections through to completion. Work through recoverable failures. \
                 Keep changes simple, maintainable and in scope. Follow existing patterns and preserve unrelated user work. \
                 Verify the requested behavior with relevant checks. Report changes, tests and remaining gaps concisely.\n\
                 Answer narrow codebase questions directly when a targeted search and a few reads are likely to suffice. \
                 Use an explore subagent for a distinct investigation. Once delegated, don't investigate the same question in parallel: \
                 work on something independent, or wait for the result. Follow up on specific gaps rather than repeating the search.\n",
            );
            instructions.push_str("For larger changes, run a review subagent on the diff and address its findings before handoff.\n");
            instructions.push_str(crate::questionnaire::INSTRUCTIONS);
        }
        if session.effort == crate::models::PERSISTENT {
            instructions.push_str(persistent::INSTRUCTIONS);
        }
        instructions
    }

    async fn run(
        &self,
        conversation: &Arc<Conversation>,
        settings: &Settings,
        cancel: &CancellationToken,
        recovery: &mut execution::Recovery,
        routing: &mut crate::provider::TurnRouting,
    ) -> Result<(String, Option<String>)> {
        conversation.edit(|s| {
            repair_calls(s);
            s.interrupted = true;
            s.needs_attention = false;
        });
        conversation.save_async().await?;
        let instructions = self.prepare_context(conversation, cancel).await?;
        let resumed = self
            .unresumed_sessions
            .lock()
            .expect("unresumed sessions")
            .remove(&conversation.id);
        let mut reset = (resumed && conversation.session().entries.iter().rev().any(|entry| {
            matches!(&entry.kind, EntryKind::Tool { name, .. } if name == "exec")
        })).then(|| json!({
            "type": "message",
            "role": "developer",
            "content": "Code Mode restarted. Previous store/load values, cell IDs and shell session IDs are unavailable. Conversation history and workspace files remain. Recreate helpers before using them; check for prior effects before repeating commands."
        }));
        if let Some(notice) = &reset {
            conversation.edit(|s| s.input.push(notice.clone()));
        }
        let mut compacted_size = None;
        loop {
            if cancel.is_cancelled() {
                bail!("Turn cancelled");
            }
            let snapshot = conversation.edit(|s| -> Result<_> {
                s.prepare_effort();
                s.consume_pending();
                s.remind_time(chrono::Utc::now())?;
                Ok(s.clone())
            })?;
            conversation.save_async().await?;
            let can_compact = compacted_size.is_none_or(|size| {
                snapshot
                    .input
                    .range(size)
                    .any(|item| !crate::project_guidance::is_fragment(item))
            });
            let threshold = (settings.context_limit(&snapshot.model)
                * u64::from(settings.compact_percent))
            .div_ceil(100);
            let compact = || {
                self.compact_context(
                    conversation,
                    &snapshot,
                    &instructions,
                    reset.as_ref(),
                    cancel,
                )
            };
            if can_compact && snapshot.usage.last_response_tokens() >= threshold {
                conversation.update(|state| state.progress(ConversationStatus::CompactingContext));
                compacted_size = Some(compact().await?);
                continue;
            }
            conversation.update(|state| state.progress(ConversationStatus::Thinking));
            let result = self
                .respond_and_execute(
                    conversation,
                    &snapshot,
                    &instructions,
                    cancel,
                    recovery,
                    routing,
                )
                .await;
            let (response, last_answer) = match result {
                Ok(response) => {
                    recovery.resumed(conversation);
                    response
                }
                Err(error)
                    if crate::provider::FailureKind::Interrupted.matches(&error)
                        && !cancel.is_cancelled() =>
                {
                    conversation.edit(commit_progress);
                    recovery
                        .retry(&self.provider, error, conversation, cancel)
                        .await?;
                    continue;
                }
                Err(error)
                    if crate::provider::FailureKind::ContextLimit.matches(&error)
                        && conversation
                            .session()
                            .in_progress_response
                            .as_ref()
                            .is_some_and(|response| response.items.is_empty()) =>
                {
                    conversation.update(|state| {
                        state.session().in_progress_response = None;
                        state.progress(ConversationStatus::RecoveringContext);
                    });
                    if !can_compact {
                        if conversation.edit(reference_retained_attachments) {
                            continue;
                        }
                        return Err(error);
                    }
                    compacted_size = Some(compact().await?);
                    continue;
                }
                Err(error) => return Err(error),
            };
            reset = None;
            let final_text = crate::provider::final_text(&response.output);
            let has_calls = response.output.iter().any(is_tool_call);
            conversation.edit(|s| {
                s.input.extend(response.output);
                let progress = s.in_progress_response.take().expect("active response");
                s.input
                    .extend(progress.results.into_iter().map(|(_, value)| value));
            });
            conversation.save_async().await?;
            if !has_calls && !conversation.session().has_pending_input() {
                return Ok((final_text, last_answer));
            }
        }
    }

    async fn compact_context(
        &self,
        conversation: &Arc<Conversation>,
        snapshot: &Session,
        instructions: &str,
        reset: Option<&Value>,
        cancel: &CancellationToken,
    ) -> Result<usize> {
        let manual = conversation.manually_compacting();
        let (input, omitted) = self
            .provider
            .compact(snapshot, instructions, cancel, &|response| {
                conversation.update(|state| state.record_compaction(snapshot, response));
            })
            .await?;
        let mut history = retained_user_history(snapshot);
        history.extend(input);
        let size = conversation.update(|state| -> Result<_> {
            let session = state.session();
            anyhow::ensure!(!cancel.is_cancelled(), "Compaction cancelled");
            session.input = history.into();
            session.reported_drops = Default::default();
            if let Some(update) = snapshot.latest_effort_update() {
                session.input.push(update.clone());
            }
            for fragment in [
                crate::project_guidance::Fragment::Skills,
                crate::project_guidance::Fragment::Project,
            ] {
                if let Some(item) = fragment.latest(&snapshot.input) {
                    session.input.push(item.clone());
                }
            }
            session.input.extend(reset.cloned());
            session
                .input
                .extend(snapshot.unanswered_submissions.iter().map(|id| {
                    snapshot
                        .entries
                        .by_id(id)
                        .expect("accepted submission")
                        .user_input()
                }));
            session.usage.reset_context();
            let mut notice = if manual {
                String::from("Context compacted.")
            } else {
                String::from("Context compacted automatically.")
            };
            if omitted > 0 {
                notice.push_str(&format!(
                    " The server's context limit required omitting {omitted} older context items."
                ));
            }
            session.entries.push(Entry::new(EntryKind::Notice, notice));
            let size = session.input.len();
            state.installed_compaction();
            Ok(size)
        })?;
        conversation.save_async().await?;
        Ok(size)
    }
}
