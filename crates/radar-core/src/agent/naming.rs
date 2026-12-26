use super::*;
use crate::store::UserMessage;

impl Harness {
    pub(super) fn name_session(
        self: &Arc<Self>,
        conversation: &Arc<Conversation>,
        mut message: UserMessage,
    ) {
        message.tagged_files.clear();
        message.skills.clear();
        message.skill_links.clear();
        conversation.set_naming(true);
        let harness = self.clone();
        let conversation = scopeguard::guard(conversation.clone(), |c| {
            c.set_naming(false);
        });
        self.runtime.as_ref().expect("live runtime").spawn(async move {
            let result = tokio::time::timeout(
                Duration::from_secs(60),
                harness.provider.session_title(&conversation.id, &message, &conversation.naming_cancel),
            ).await.context("Session naming timed out").and_then(|result| result);
            match result {
                Ok(title) => {
                    let worker = Arc::clone(&conversation);
                    tokio::task::spawn_blocking(move || {
                        let mut writer = worker.writer(Priority::Background);
                        if worker.deleted() || worker.session().title_manually_set {
                            return;
                        }
                        worker.edit(|session| session.title = title);
                        if let Err(error) = writer.save() {
                            worker.edit(|session| session.entries.push(Entry::new(
                                EntryKind::Notice,
                                format!("Could not save the automatic session title: {error:#}. The title is retained in memory; keep Radar open, free disk space or fix permissions, then retry saving."),
                            )));
                        }
                    }).await.expect("session naming worker");
                }
                Err(error) => {
                    if !conversation.naming_cancel.is_cancelled() {
                        eprintln!("Automatic session naming failed; keeping the first-message title: {error:#}");
                    }
                }
            }
            harness.catalog_revision.fetch_add(1, Ordering::Release);
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{completed, gated_server, until};

    fn answer(text: &str) -> (u16, String) {
        (
            200,
            completed(
                json!([{"type":"message", "role":"assistant", "id":"answer", "phase":"final_answer", "content":[{"type":"output_text", "text":text}]}]),
            ),
        )
    }

    #[tokio::test]
    async fn first_message_naming_is_independent_durable_and_respects_late_changes() {
        for scenario in [
            "new",
            "existing",
            "rename",
            "delete",
            "provider failure",
            "invalid title",
        ] {
            let dir = tempfile::tempdir().unwrap();
            let store = crate::test_support::authenticated_store(dir.path().join("state"));
            let (url, mut requests, server) = gated_server().await;
            let h = Harness::with_provider(
                store.clone(),
                vec![],
                Provider::fixture(store.clone(), url),
            )
            .unwrap();
            let session = Session::new(dir.path().into(), &Settings::default());
            let id = session.id.clone();
            let first = "Diagnose λ cache corruption\nKeep all of this second line.";
            if scenario == "existing" {
                h.insert(session);
                h.send(&id, "first", first.into(), Settings::default())
                    .unwrap();
            } else {
                h.send_new(session, "first", first.into(), Settings::default())
                    .unwrap();
            }
            let c = h.get(&id).unwrap();
            let mut naming_reply = None;
            for _ in 0..2 {
                let (request, reply) = requests.recv().await.unwrap();
                let body: Value =
                    serde_json::from_str(request.split_once("\r\n\r\n").unwrap().1).unwrap();
                if body["tools"] == json!([]) {
                    assert_eq!(body["model"], crate::models::LUNA.id);
                    assert_eq!(body["tool_choice"], "none");
                    let input = body["input"].as_array().unwrap();
                    assert_eq!(input[0]["role"], "developer");
                    assert_eq!(input[1..], [json!({"role":"user", "content":first})]);
                    assert!(body.get("service_tier").is_none());
                    naming_reply = Some(reply);
                } else {
                    reply.send(answer("Main response")).unwrap();
                }
            }
            until(h.subscribe(), || !c.is_turn_active()).await;
            assert!(!c.idle_body());
            assert_eq!(c.status(), ConversationStatus::Completed);
            let main_output = crate::test_support::activity(&store).totals.tokens.output;
            assert!(main_output > 0);
            let fallback = c.snapshot().title;
            assert_eq!(fallback, "Diagnose λ cache corruption");
            h.evict_inactive().unwrap();
            assert!(
                h.get(&id).is_some(),
                "pending naming must prevent stale detached writes"
            );
            h.send(&id, "first", first.into(), Settings::default())
                .unwrap();
            match scenario {
                "rename" => h.edit(&id, |s| s.rename(fallback.clone())).unwrap(),
                "delete" => h.remove(&id).unwrap(),
                _ => h
                    .edit(&id, |s| s.set_draft("Unsent draft must survive".into()))
                    .unwrap(),
            }
            naming_reply
                .unwrap()
                .send(match scenario {
                    "provider failure" => (400, "Naming unavailable".into()),
                    "invalid title" => answer("A title\nand unwanted explanation"),
                    _ => answer("Repair λ cache corruption"),
                })
                .unwrap();
            until(h.subscribe(), || c.idle_body()).await;
            assert_eq!(
                crate::test_support::activity(&store).totals.tokens.output,
                main_output,
                "count only the ordinary response, even after deletion"
            );
            if scenario == "delete" {
                assert!(store.load_session(&id).is_err());
                assert!(h.summaries().is_empty());
                let report = crate::test_support::activity(&store);
                assert_eq!(report.totals.prompts, 1);
                assert!(report.sessions[&id].title.is_none());
            } else {
                let saved = store.load_session(&id).unwrap();
                let expected =
                    if matches!(scenario, "rename" | "provider failure" | "invalid title") {
                        fallback.as_str()
                    } else {
                        "Repair λ cache corruption"
                    };
                assert_eq!(saved.title, expected, "{scenario}");
                assert!(!saved.needs_attention);
                assert_eq!(saved.entries.len(), 2);
                assert_eq!(saved.entries[0].text, first);
                assert_eq!(saved.entries[1].text, "Main response");
                assert_eq!(
                    saved.input.len(),
                    2,
                    "naming must not enter the agent context"
                );
                if scenario != "rename" {
                    assert_eq!(saved.draft.text, "Unsent draft must survive");
                }
                h.evict_inactive().unwrap();
                let c = h.load(&id).unwrap();
                assert_eq!(c.snapshot().title, expected);
                h.send(
                    &id,
                    "second",
                    "A different topic".into(),
                    Settings::default(),
                )
                .unwrap();
                let (request, reply) = requests.recv().await.unwrap();
                let body: Value =
                    serde_json::from_str(request.split_once("\r\n\r\n").unwrap().1).unwrap();
                assert_ne!(body["tools"], json!([]), "later messages must not rename");
                reply.send(answer("Second response")).unwrap();
                until(h.subscribe(), || !c.is_turn_active()).await;
                assert_eq!(store.load_session(&id).unwrap().title, expected);
            }
            assert!(requests.try_recv().is_err());
            server.abort();
        }
    }
}
