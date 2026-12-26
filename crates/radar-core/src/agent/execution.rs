use super::*;
use crate::provider::{Delta, Response};
use crate::store::InProgressResponse;

const MAX_RECOVERIES: u8 = 3;

#[derive(Default)]
pub(super) struct Recovery {
    attempts: u8,
    notice: Option<String>,
}
impl Recovery {
    fn notice(&mut self, conversation: &Conversation, message: String) {
        conversation.edit(|session| {
            if let Some(id) = &self.notice {
                session.entries.by_id_mut(id).expect("recovery notice").text = message;
            } else {
                let entry = Entry::new(EntryKind::Notice, message);
                self.notice = Some(entry.id.clone());
                session.entries.push(entry);
            }
        });
    }

    pub(super) async fn retry(
        &mut self,
        provider: &Provider,
        error: anyhow::Error,
        conversation: &Arc<Conversation>,
        cancel: &CancellationToken,
    ) -> Result<()> {
        if self.attempts == MAX_RECOVERIES {
            self.notice(conversation, "Automatic retries exhausted.".into());
            self.notice = None;
            return Err(error).context("Send a message to continue.");
        }
        self.attempts += 1;
        self.notice(
            conversation,
            format!("Retrying… ({}/{MAX_RECOVERIES})", self.attempts),
        );
        conversation.update(|s| s.progress(ConversationStatus::Connecting));
        conversation.save_async().await?;
        tokio::select! {
            _ = cancel.cancelled() => bail!("Turn cancelled"),
            _ = provider.retry_delay(Duration::from_secs(1 << (self.attempts - 1))) => Ok(())
        }
    }
    pub(super) fn stopped(&mut self, conversation: &Conversation, cancelled: bool) {
        if self.notice.is_some() {
            self.notice(
                conversation,
                if cancelled {
                    "Automatic retry stopped."
                } else {
                    "Could not continue automatically."
                }
                .into(),
            );
        }
        self.notice = None;
    }
    pub(super) fn resumed(&mut self, conversation: &Conversation) {
        self.attempts = 0;
        if self.notice.is_some() {
            self.notice(conversation, "Reconnected.".into());
            self.notice = None;
        }
    }
}

impl Harness {
    pub(super) async fn respond_and_execute(
        &self,
        conversation: &Arc<Conversation>,
        snapshot: &Session,
        instructions: &str,
        cancel: &CancellationToken,
        recovery: &mut Recovery,
        routing: &mut crate::provider::TurnRouting,
    ) -> Result<(Response, Option<String>)> {
        conversation.edit(|s| s.in_progress_response = Some(InProgressResponse::default()));
        let work_cancel = cancel.child_token();
        let (items, mut received) = tokio::sync::mpsc::unbounded_channel();
        let emit = |delta| match delta {
            Delta::OutputItem { index, item } => {
                if item["type"] == "message" && item["phase"] == "commentary" {
                    conversation.update(|state| state.commentary_done(item["id"].as_str()));
                }
                items.send((index, item)).expect("live response consumer");
            }
            Delta::Retrying(status) => {
                conversation.update(|state| state.progress(ConversationStatus::Retrying(status)));
            }
            Delta::Text {
                id,
                text,
                reasoning,
            } => {
                if !text.is_empty() {
                    conversation.update(|state| state.stream_text(&id, text, reasoning));
                }
            }
        };
        let request = async {
            futures_util::FutureExt::catch_unwind(std::panic::AssertUnwindSafe(
                self.provider
                    .respond(snapshot, instructions, routing, &work_cancel, &emit),
            ))
            .await
            .unwrap_or_else(|_| {
                Err(anyhow::anyhow!(
                    "Provider task panicked. Inspect completed tool work before continuing."
                ))
            })
        };
        tokio::pin!(request);
        let mut response = None;
        let mut next_index = 0;
        let mut active = None;
        let result = async {
            loop {
                tokio::select! {
                    biased;
                    _ = cancel.cancelled() => bail!("Turn cancelled"),
                    result = &mut request, if response.is_none() => {
                        let completed = result?;
                        let last_answer = conversation.update(|state| {
                            state.record_response(snapshot, &completed);
                            let session = state.session();
                            let progress = session.in_progress_response.as_mut().expect("active response");
                            while let Ok((index, item)) = received.try_recv() {
                                progress.items.insert(index, item);
                            }
                            if crate::provider::handled_request(&completed.output) {
                                session.unanswered_submissions.clear();
                            }
                            let answer = reconcile_text(session, &completed.output);
                            session.record_reasoning_drops(&completed.reasoning_drops);
                            if let Some(id) = &answer {
                                state.progress(ConversationStatus::Writing(id.clone()));
                            }
                            answer
                        });
                        response = Some((completed, last_answer));
                        conversation.save_async().await?;
                    }
                    result = async {
                        match &mut active {
                            Some(work) => work.await,
                            None => std::future::pending().await,
                        }
                    } => {
                        active = None;
                        result?;
                    }
                    Some((index, item)) = received.recv() => {
                        record_item(conversation, index, item);
                        conversation.save_async().await?;
                    }
                }
                while active.is_none() {
                    let item = conversation.session()
                        .in_progress_response
                        .as_ref()
                        .expect("active response")
                        .items
                        .get(&next_index)
                        .cloned();
                    let Some(call) = item else { break };
                    let index = next_index;
                    next_index += 1;
                    if is_tool_call(&call) {
                        active = Some(Box::pin(execute_call(
                            conversation.clone(),
                            index,
                            call,
                            work_cancel.clone(),
                        )));
                    }
                }
                if response
                    .as_ref()
                    .is_some_and(|(response, _)| next_index == response.output.len())
                    && received.is_empty()
                    && active.is_none()
                {
                    return Ok(response.take().expect("completed response"));
                }
            }
        }.await;
        if let Err(error) = &result {
            let dropped =
                crate::provider::FailureKind::Interrupted.matches(error) && !cancel.is_cancelled();
            if !dropped {
                work_cancel.cancel();
            }
            while let Ok((index, item)) = received.try_recv() {
                record_item(conversation, index, item);
            }
            if let Some(work) = active {
                let started = {
                    let session = conversation.session();
                    let call = &session
                        .in_progress_response
                        .as_ref()
                        .expect("active response")
                        .items[&(next_index - 1)];
                    session
                        .entries
                        .by_id(call["call_id"].as_str().expect("validated call"))
                        .is_some()
                };
                if dropped && started {
                    recovery.notice(
                        conversation,
                        "Waiting for the current tool to finish…".into(),
                    );
                }
                if !dropped || started {
                    work.await.context("Could not settle interrupted tool work. Inspect tool results and fix storage before continuing")?;
                }
            }
            if dropped && !cancel.is_cancelled() {
                conversation.edit(|session| -> Result<()> {
                    let progress = session
                        .in_progress_response
                        .as_ref()
                        .expect("active response");
                    let completed_ids: HashSet<_> = progress
                        .items
                        .values()
                        .filter_map(|item| {
                            progress
                                .text_rows
                                .get(item["id"].as_str()?)
                                .map(String::as_str)
                        })
                        .collect();
                    let partial: Vec<_> = session
                        .entries
                        .range(snapshot.entries.len())
                        .filter(|e| {
                            (matches!(e.kind, EntryKind::Reply { .. } | EntryKind::Reasoning))
                                && !completed_ids.contains(e.id.as_str())
                        })
                        .map(|e| e.id.clone())
                        .collect();
                    let pending: Vec<_> = progress
                        .items
                        .iter()
                        .filter(|(index, item)| {
                            is_tool_call(item) && !progress.results.contains_key(index)
                        })
                        .map(|(i, item)| (*i, item.clone()))
                        .collect();
                    for id in partial {
                        let entry = session.entries.by_id_mut(&id).expect("partial entry");
                        entry.kind = EntryKind::Notice;
                        entry
                            .text
                            .insert_str(0, "Interrupted partial output (not sent on retry):\n");
                    }
                    for (index, item) in pending {
                        let id = item["call_id"].as_str().expect("validated call");
                        if session.entries.by_id(id).is_some() {
                            bail!(
                                "Response interrupted during tool {id}. Its outcome is unknown. Inspect its effects before continuing."
                            );
                        }
                        let kind = if item["type"] == "custom_tool_call" {
                            "custom_tool_call_output"
                        } else {
                            "function_call_output"
                        };
                        session.in_progress_response.as_mut().expect("active response").results.insert(index,
                            json!({"type":kind, "call_id":id, "output":"Not executed: the response was interrupted before this call was dispatched."}));
                    }
                    Ok(())
                })?;
            }
        }
        result
    }
}

fn record_item(conversation: &Conversation, index: usize, item: Value) {
    conversation.edit(|session| {
        session
            .in_progress_response
            .as_mut()
            .expect("active response")
            .items
            .insert(index, item);
    });
}

async fn execute_call(
    conversation: Arc<Conversation>,
    index: usize,
    call: Value,
    cancel: CancellationToken,
) -> Result<()> {
    if cancel.is_cancelled() {
        return Ok(());
    }
    let name = call["name"]
        .as_str()
        .expect("validated tool name")
        .to_owned();
    let call_id = call["call_id"]
        .as_str()
        .expect("validated call ID")
        .to_owned();
    let custom = call["type"] == "custom_tool_call";
    let input = call[if custom { "input" } else { "arguments" }]
        .as_str()
        .expect("validated tool input")
        .to_owned();
    let clock = call["namespace"] == "clock";
    let label = if clock {
        format!("clock.{name}")
    } else {
        name.clone()
    };
    let deadline = conversation.update(|state| {
        state.progress(ConversationStatus::RunningTool(label.clone()));
        state.start_tool(&call_id, &label, None);
        let session = state.session();
        session.entries.push(Entry {
            id: call_id.clone(),
            text: String::new(),
            kind: EntryKind::Tool {
                name: label,
                input: input.clone(),
                output: String::new(),
                complete: false,
                failed: false,
                command_status: None,
                cell_id: None,
                parent: None,
                media: vec![],
                web: None,
            },
        });
        session.persistent_deadline
    });
    conversation.save_async().await?;
    let result = if deadline.is_some_and(|end| chrono::Utc::now() >= end) {
        Err(anyhow::anyhow!("Not executed: Persistent deadline reached"))
    } else if clock {
        conversation
            .clock_call(&name, &input, &call_id, &cancel, deadline)
            .await
    } else {
        let conv = conversation.clone();
        let parent = call_id.clone();
        let tool_cancel = cancel.clone();
        tokio::task::spawn_blocking(move || {
            conv.code
                .invoke(&name, &input, &parent, &tool_cancel, &conv.live_calls)
        })
        .await
        .inspect_err(|_| {
            conversation.update(|state| state.finish_tool(&call_id, cancel.is_cancelled(), true))
        })?
    };
    let output = result.unwrap_or_else(|error| {
        let mut output = crate::media::Output::text(format!("Tool error: {error:#}"));
        output.failed = true;
        output
    });
    let summary = output.summary();
    let media_items = output.media();
    let history = json!({"type":if custom { "custom_tool_call_output" } else { "function_call_output" },
                "call_id":call_id,"output":output.history()});
    conversation.update(|state| {
        state.finish_tool(&call_id, cancel.is_cancelled(), output.failed);
        let session = state.session();
        let entry = session
            .entries
            .by_id_mut(&call_id)
            .expect("started tool entry");
        let EntryKind::Tool {
            output: result,
            media,
            complete,
            failed,
            cell_id,
            ..
        } = &mut entry.kind
        else {
            unreachable!("started tool entry");
        };
        *failed = output.failed;
        *cell_id = output.cell_id.clone();
        *result = summary;
        *media = media_items;
        *complete = true;
        session
            .in_progress_response
            .as_mut()
            .expect("active response")
            .results
            .insert(index, history);
    });
    conversation.save_async().await
}

#[cfg(test)]
mod tests;
