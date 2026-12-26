use super::*;
use crate::test_support::{StreamingRequest, completed, poll_until, streaming_server, until};

struct Fixture {
    dir: tempfile::TempDir,
    h: Arc<Harness>,
    c: Arc<Conversation>,
    endpoint: String,
    requests: tokio::sync::mpsc::UnboundedReceiver<StreamingRequest>,
    server: tokio::task::JoinHandle<()>,
}
impl Fixture {
    async fn new() -> Self {
        Self::with_clock(Default::default()).await
    }
    async fn with_clock(clock: crate::test_support::FixtureClock) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let store = crate::test_support::authenticated_store(dir.path().join("state"));
        let (endpoint, requests, server) = streaming_server().await;
        let mut provider = Provider::fixture(store.clone(), endpoint.clone());
        provider.retry_clock = Some(clock);
        let h = Harness::with_provider(store, vec![], provider).unwrap();
        let mut session = Session::new(dir.path().into(), &Settings::default());
        session.rename("Early execution fixture".into());
        session.accept("Run the task".into());
        session.consume_pending();
        let c = h.insert(session);
        h.start(&c.id, Settings::default()).unwrap();
        Self {
            dir,
            h,
            c,
            endpoint,
            requests,
            server,
        }
    }
    async fn request(&mut self) -> StreamingRequest {
        self.requests.recv().await.unwrap()
    }
    fn saved(&self) -> Session {
        self.h.store.load_session(&self.c.id).unwrap()
    }
    async fn release_cell(&self) {
        let c = self.c.clone();
        tokio::task::spawn_blocking(move || {
            c.code.exec_output(
                "store('release', true)",
                "test-control",
                &CancellationToken::new(),
            )
        })
        .await
        .unwrap()
        .unwrap();
    }
    async fn settled(&self) {
        until(self.h.subscribe(), || !self.c.is_turn_active()).await;
        self.c.code.settle_stopped_calls().await;
        self.c.code.shell().settled().await;
        assert!(!self.c.is_executing());
    }
    async fn finish(&mut self) {
        self.request()
            .await
            .reply
            .send(completed(json!([{
                "type":"message", "id":"final", "role":"assistant", "phase":"final_answer",
                "content":[{"type":"output_text", "text":"Finished"}]
            }])))
            .unwrap();
        until(self.h.subscribe(), || !self.c.is_turn_active()).await;
        assert!(!self.c.snapshot().needs_attention);
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        self.h.stop_all();
        self.server.abort();
    }
}

#[tokio::test]
async fn persistent_clock_wakes_for_steering_and_survives_compaction() -> Result<()> {
    use crate::models::{ASTRA, PERSISTENT};
    let mut f = Fixture::new().await;
    f.finish().await;
    let settings = Settings::default();
    let id = f.c.id.clone();
    f.h.edit(&id, |s| {
        s.select_model(ASTRA.id, &settings);
        s.effort = PERSISTENT.into();
    })?;
    std::fs::write(f.dir.path().join("job.txt"), "Finish when the queue drains")?;
    std::fs::write(f.dir.path().join("queue.png"), crate::media::tests::png())?;
    let instruction = "Monitor @job.txt using @queue.png";
    f.h.send(&id, "monitor", instruction.into(), settings.clone())?;
    let first = f.request().await;
    let task = first.body["input"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["role"] == "user" && item["content"].is_array())
        .unwrap();
    assert!(task.to_string().contains("Finish when the queue drains"));
    assert!(
        task["content"]
            .as_array()
            .unwrap()
            .iter()
            .any(|part| part["type"] == "input_image")
    );
    fn clock(body: &Value) -> Option<&Value> {
        body["tools"]
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["type"] == "namespace" && t["name"] == "clock")
    }
    fn cutoff(body: &Value) -> &str {
        body["input"]
            .as_array()
            .unwrap()
            .iter()
            .rev()
            .find_map(|item| {
                let text = item["content"].as_str()?;
                Some(text.split_once("</current_time_reminder>")?.1.trim())
            })
            .expect("deadline after current time")
    }
    let tools = clock(&first.body).unwrap()["tools"].as_array().unwrap();
    for name in ["curr_time", "sleep"] {
        assert!(tools.iter().any(|tool| tool["name"] == name));
    }
    assert_eq!(first.body["reasoning"]["effort"], "disabled");
    let deadline = cutoff(&first.body);
    assert!(!deadline.is_empty());

    first.reply.send(json!({"type":"response.completed", "response":{
        "status":"completed", "usage":{"input_tokens":settings.context_limit(ASTRA.id)},
        "output":[
            {"type":"function_call","namespace":"clock","name":"curr_time","arguments":"{}","call_id":"read"},
            {"type":"function_call","namespace":"clock","name":"sleep","arguments":r#"{"duration_ms":3600000}"#,"call_id":"nap"}
        ]
    }}).to_string())?;
    until(f.h.subscribe(), || {
        f.c.tool_stop_state("nap").is_some() || !f.c.is_turn_active()
    })
    .await;
    assert!(f.c.tool_stop_state("nap").is_some());
    f.h.send(&id, "steer", "Check now".into(), settings.clone())?;
    let compact = f.request().await;
    let input = compact.body["input"].as_array().unwrap();
    assert_eq!(input.last().unwrap()["type"], "compaction_trigger");
    for call in ["read", "nap"] {
        assert!(
            input
                .iter()
                .any(|item| item["type"] == "function_call_output" && item["call_id"] == call)
        );
        assert!(matches!(
            f.saved().entries.by_id(call).unwrap().kind,
            EntryKind::Tool {
                complete: true,
                failed: false,
                ..
            }
        ));
    }
    compact.reply.send(completed(
        json!([{"type":"compaction","encrypted_content":"opaque"}]),
    ))?;
    let resumed = f.request().await;
    assert!(clock(&resumed.body).is_some());
    assert_eq!(resumed.body["reasoning"]["effort"], "disabled");
    assert_eq!(cutoff(&resumed.body), deadline);
    let messages: Vec<_> = resumed.body["input"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|item| item["role"] == "user" || item["type"] == "compaction")
        .collect();
    assert_eq!(messages.len(), 4);
    assert_eq!(messages[0]["content"], "Run the task");
    assert_eq!(messages[1], task);
    assert_eq!(messages[2]["type"], "compaction");
    assert_eq!(messages[3]["content"], "Check now");
    let too_large = json!({"type":"error","error":{"code":"context_length_exceeded"}}).to_string();
    resumed.reply.send(too_large.clone())?;
    let reduced = f.request().await;
    let input = reduced.body["input"].as_array().unwrap();
    let task = input
        .iter()
        .find(|item| item["content"].is_array() && item["role"] == "user")
        .unwrap();
    let parts = task["content"].as_array().unwrap();
    assert_eq!(parts[0]["text"], instruction);
    assert!(parts.iter().all(|part| part["type"] == "input_text"));
    let saved = f.saved();
    let EntryKind::User { tagged_files, .. } = &saved.entries.by_id("monitor").unwrap().kind else {
        panic!()
    };
    let references: String = parts
        .iter()
        .skip(1)
        .map(|part| part["text"].as_str().unwrap())
        .collect();
    assert_eq!(tagged_files.len(), 2);
    for file in tagged_files {
        assert!(references.contains(file.snapshot.to_str().unwrap()));
    }
    assert!(!references.contains("Finish when the queue drains"));
    assert!(input.iter().any(|item| item["content"] == "Check now"));
    reduced.reply.send(too_large)?;
    tokio::select! {
        _ = until(f.h.subscribe(), || !f.c.is_turn_active()) => {},
        _ = f.requests.recv() => panic!("recompacted without new work"),
    }
    assert_eq!(f.c.status(), ConversationStatus::NeedsAttention);

    for (choice, wire) in [("high", "high"), (PERSISTENT, "disabled")] {
        f.h.edit(&id, |s| s.effort = choice.into())?;
        f.h.send(&id, choice, "Another task".into(), settings.clone())?;
        let req = f.request().await;
        assert_eq!(clock(&req.body).is_some(), choice == PERSISTENT);
        let update = req.body["input"]
            .as_array()
            .unwrap()
            .iter()
            .rev()
            .find(|item| item["type"] == "configuration_update")
            .unwrap();
        assert_eq!(update["reasoning"]["effort"], wire);
        req.reply.send(completed(json!([])))?;
        f.settled().await;
    }
    f.h.edit(&id, |s| s.select_model(crate::models::SOL.id, &settings))?;
    f.h.send(&id, "switch", "Continue".into(), settings)?;
    let switched = f.request().await;
    assert!(clock(&switched.body).is_none());
    assert_eq!(switched.body["reasoning"]["effort"], f.saved().effort);
    assert!(
        !switched.body["input"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["type"] == "configuration_update")
    );
    switched.reply.send(completed(json!([])))?;
    f.settled().await;
    Ok(())
}

fn drops(session: &Session) -> Vec<Vec<crate::store::ReasoningDrop>> {
    session
        .entries
        .iter()
        .filter_map(|entry| match &entry.kind {
            EntryKind::ReasoningDrops { items } => Some(items.clone()),
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn reasoning_drop_notices_survive_clean_continuation_and_full_replay() -> Result<()> {
    use crate::store::ReasoningDrop;
    let mut f = Fixture::new().await;
    let a = json!({"type":"reasoning","action":"removed","id":"rs_a","reason":"prefix_mismatch"});
    let b = json!({"type":"reasoning","action":"removed","id":"rs_b","reason":"other_reason"});
    let completion = |id: &str, output: Value, transformations: Value| {
        json!({"type":"response.completed","response":{"status":"completed","id":id,
            "output":output,"input_transformations":transformations}})
        .to_string()
    };
    f.request().await.reply.send(completion(
        "tool-response",
        json!([call("run", "text('done')")]),
        json!([
            null, {"type":"reasoning","action":"kept"}, {"type":"message","action":"removed"},
            {"type":"reasoning","action":"removed","reason":"turn_boundary"}, a, a, b
        ]),
    ))?;
    let chained = f.request().await;
    assert_eq!(chained.body["previous_response_id"], "tool-response");
    assert_eq!(chained.body["input"][0]["call_id"], "run");
    let first = vec![
        ReasoningDrop {
            id: Some("rs_a".into()),
            reason: Some("prefix_mismatch".into()),
        },
        ReasoningDrop {
            id: Some("rs_b".into()),
            reason: Some("other_reason".into()),
        },
    ];
    let saved = f.saved();
    assert_eq!(drops(&saved), std::slice::from_ref(&first));
    assert!(
        saved
            .entries
            .iter()
            .all(|entry| !entry.text.contains("prefix_mismatch"))
    );
    chained.reply.send(completed(json!([])))?;
    f.settled().await;

    let store = f.h.store.clone();
    let reopened = Harness::with_provider(
        store.clone(),
        vec![],
        Provider::fixture(store, f.endpoint.clone()),
    )?;
    let id = f.c.id.clone();
    reopened.send(&id, "more", "Continue".into(), Settings::default())?;
    let full = f.request().await;
    assert!(full.body.get("previous_response_id").is_none());
    assert!(
        full.body["input"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["type"] == "custom_tool_call_output")
    );
    assert!(!full.body.to_string().contains("prefix_mismatch"));
    full.reply
        .send(completion("replay", json!([]), json!([a, b])))?;
    until(reopened.subscribe(), || {
        !reopened.get(&id).unwrap().is_turn_active()
    })
    .await;
    assert_eq!(
        drops(&reopened.store.load_session(&id)?),
        std::slice::from_ref(&first)
    );

    reopened.send(&id, "next", "One more".into(), Settings::default())?;
    let next = f.request().await;
    next.reply.send(completion(
        "last",
        json!([]),
        json!([b, {"type":"reasoning","action":"removed","id":"rs_c"}]),
    ))?;
    until(reopened.subscribe(), || {
        !reopened.get(&id).unwrap().is_turn_active()
    })
    .await;
    assert_eq!(
        drops(&reopened.store.load_session(&id)?),
        vec![
            first,
            vec![ReasoningDrop {
                id: Some("rs_c".into()),
                reason: None,
            }],
        ]
    );
    Ok(())
}

#[tokio::test]
async fn anonymous_reasoning_drops_only_reset_when_context_is_replaced() -> Result<()> {
    use crate::store::ReasoningDrop;
    let mut f = Fixture::new().await;
    let settings = Settings::default();
    let id = f.c.id.clone();
    let drop_item =
        json!({"type":"reasoning","action":"removed","id":"rs_1","reason":"prefix_mismatch"});
    let expected_drop = vec![ReasoningDrop {
        id: Some("rs_1".into()),
        reason: Some("prefix_mismatch".into()),
    }];
    let completion = |items: Value, output: Value| {
        json!({"type":"response.completed","response":{
            "status":"completed","output":output,"input_transformations":items
        }})
        .to_string()
    };
    f.request()
        .await
        .reply
        .send(completion(json!([drop_item]), json!([])))?;
    f.settled().await;
    let mut expected = vec![expected_drop.clone()];
    assert_eq!(drops(&f.saved()), expected);

    for boundary in [
        "failed compaction",
        "successful compaction",
        "account change",
    ] {
        if boundary == "account change" {
            f.h.edit(&id, |s| s.context_account = Some("previous account".into()))?;
        } else {
            f.h.compact(&id, &Settings::default())?;
            let req = f.request().await;
            req.reply.send(if boundary == "failed compaction" {
                json!({"type":"response.failed","response":{"error":{"message":"fixture failure"}}})
                    .to_string()
            } else {
                completion(
                    json!([{"type":"reasoning","action":"removed","id":"compaction-only"}]),
                    json!([{"type":"compaction","encrypted_content":"opaque"}]),
                )
            })?;
            f.settled().await;
        }
        f.h.send(&id, boundary, "Continue".into(), settings.clone())?;
        let req = f.request().await;
        assert!(!req.body.to_string().contains("prefix_mismatch"));
        req.reply.send(completion(json!([drop_item]), json!([])))?;
        f.settled().await;
        if boundary != "failed compaction" {
            expected.push(expected_drop.clone());
        }
        assert_eq!(drops(&f.saved()), expected, "{boundary}");
    }
    Ok(())
}

fn call(id: &str, source: &str) -> Value {
    json!({"type":"custom_tool_call", "id":format!("item-{id}"), "call_id":id,
        "name":"exec", "input":source, "status":"completed"})
}
fn done(index: usize, item: &Value) -> String {
    format!(
        "{}\n\n",
        json!({"type":"response.output_item.done", "output_index":index, "item":item})
    )
}
fn result(session: &Session, id: &str) -> Option<String> {
    session
        .entries
        .by_id(id)
        .and_then(|entry| match &entry.kind {
            EntryKind::Tool {
                output,
                complete: true,
                ..
            } => Some(output.clone()),
            _ => None,
        })
}
const HOLD: &str = "while (!load('release')) await new Promise(r => setTimeout(r, 1));";

#[tokio::test]
async fn routing_follows_tool_calls_and_retries_but_not_the_next_turn() -> Result<()> {
    let mut f = Fixture::new().await;
    let first = f.request().await;
    assert!(
        first.body["client_metadata"]
            .get("x-codex-turn-state")
            .is_none()
    );
    let metadata = json!({"type":"response.metadata","headers":{"X-Codex-Turn-State":["route-a"]}});
    let tool = call("inspect", "text('inspected')");
    let complete = json!({"type":"response.completed","response":{
        "id":"tool-step","status":"completed","output":[tool]
    }});
    first.reply.send(format!("{metadata}\n{complete}"))?;
    let followup = f.request().await;
    assert_eq!(followup.body["previous_response_id"], "tool-step");
    assert_eq!(
        followup.body["client_metadata"]["x-codex-turn-state"],
        "route-a"
    );
    let replacement =
        json!({"type":"response.metadata","headers":{"x-codex-turn-state":"route-b"}});
    let busy = json!({"type":"error","status":503,"error":{"message":"Unavailable"}});
    followup.reply.send(format!("{replacement}\n{busy}"))?;
    let retry = f.request().await;
    assert!(retry.body.get("previous_response_id").is_none());
    assert_eq!(
        retry.body["client_metadata"]["x-codex-turn-state"],
        "route-a"
    );
    retry.reply.send(
        json!({"type":"response.completed","response":{
            "id":"recovered","status":"completed","output":[]
        }})
        .to_string(),
    )?;
    f.settled().await;
    f.h.send(&f.c.id, "next", "Continue".into(), Settings::default())?;
    let next = f.request().await;
    assert_eq!(next.body["previous_response_id"], "recovered");
    assert!(
        next.body["client_metadata"]
            .get("x-codex-turn-state")
            .is_none()
    );
    next.reply.send(completed(json!([])))?;
    f.settled().await;
    Ok(())
}

#[tokio::test]
async fn transient_recovery_preserves_partial_reasoning_and_reuses_completed_tool_results()
-> Result<()> {
    let mut f = Fixture::new().await;
    let summary = json!({"type":"response.reasoning_summary_text.delta",
        "item_id":"rs_partial","summary_index":0,"delta":"Reviewing the fixture"});
    let failure = json!({"type":"response.failed","response":{"error":{
        "message":"An error occurred while processing your request. You can retry your request, or contact us through our help center at help.openai.com if the error persists. Please include the request ID req_fixture in your message."
    }}});
    let first = f.request().await;
    first.reply.send(failure.to_string())?;
    let request = f.request().await;
    assert_eq!(request.body["input"], first.body["input"]);
    let metadata = json!({"type":"response.metadata","headers":{"x-codex-turn-state":"route"}});
    request
        .reply
        .send(format!("{metadata}\n{summary}\n{failure}"))?;

    let resumed = f.request().await;
    assert_eq!(
        resumed.body["client_metadata"]["x-codex-turn-state"],
        "route"
    );
    assert!(
        f.saved()
            .entries
            .iter()
            .any(|entry| matches!(entry.kind, EntryKind::Notice)
                && entry.text.contains("Reviewing the fixture"))
    );
    assert!(!resumed.body.to_string().contains("Reviewing the fixture"));
    let tool = call("inspect", "text('inspected fixture')");
    resumed.reply.send(done(0, &tool))?;
    poll_until(|| result(&f.saved(), "inspect").is_some()).await;
    resumed
        .reply
        .send(json!({"type":"error","status":503,"error":{"message":"Unavailable"}}).to_string())?;

    let retry = f.request().await;
    assert!(retry.body.get("previous_response_id").is_none());
    let history = retry.body["input"].as_array().unwrap();
    assert!(history.contains(&tool));
    assert!(history.iter().any(|item| {
        item["call_id"] == "inspect"
            && item["output"]
                .as_str()
                .is_some_and(|text| text.contains("inspected fixture"))
    }));
    assert!(!retry.body.to_string().contains("Reviewing the fixture"));
    retry.reply.send(completed(json!([])))?;
    f.settled().await;
    assert_eq!(f.c.status(), ConversationStatus::Completed);
    assert!(!f.saved().needs_attention);
    Ok(())
}

#[tokio::test]
async fn provider_codes_survive_repeated_failures_without_entering_chat_or_replay() -> Result<()> {
    let mut f = Fixture::new().await;
    let summary = json!({"type":"response.reasoning_summary_text.delta",
        "item_id":"rs_fixture","summary_index":0,"delta":"Reviewing results"});
    let failure = json!({"type":"response.failed","response":{"error":{
        "code":"server_overloaded","message":"Fixture failure (server_overloaded), request ID req_123"
    }}});
    for _ in 0..=MAX_RECOVERIES {
        let request = f.request().await;
        assert!(!request.body.to_string().contains("server_overloaded"));
        request.reply.send(format!("{summary}\n{failure}"))?;
    }
    f.settled().await;
    assert!(f.saved().needs_attention);
    f.h.send(&f.c.id, "retry", "Continue".into(), Settings::default())?;
    let retry = f.request().await;
    assert!(!retry.body.to_string().contains("server_overloaded"));
    retry
        .reply
        .send(json!({"type":"error","status":429,"code":"insufficient_quota"}).to_string())?;
    f.settled().await;

    let saved = f.saved();
    let errors: Vec<_> = saved
        .entries
        .iter()
        .filter_map(|entry| {
            let EntryKind::ProviderError { code } = &entry.kind else {
                return None;
            };
            assert!(!entry.text.contains(code));
            Some((code.as_str(), &entry.text))
        })
        .collect();
    assert_eq!(errors.len(), 2);
    assert_eq!(errors[0].0, "server_overloaded");
    assert!(errors[0].1.contains("req_123"));
    assert_eq!(errors[1].0, "insufficient_quota");
    Ok(())
}

#[tokio::test]
async fn context_limit_recovery_keeps_the_request_and_later_steering_in_order() {
    let mut f = Fixture::new().await;
    f.finish().await;
    std::fs::write(f.dir.path().join("notes.txt"), "Old attachment").unwrap();
    f.h.send(
        &f.c.id,
        "notes",
        "Read @notes.txt".into(),
        Settings::default(),
    )
    .unwrap();
    f.finish().await;
    f.h.send(
        &f.c.id,
        "one",
        "Stop editing and show the diff.".into(),
        Settings::default(),
    )
    .unwrap();
    f.request()
        .await
        .reply
        .send(json!({"type":"error","error":{"code":"context_length_exceeded"}}).to_string())
        .unwrap();
    let native = f.request().await;
    assert_eq!(
        native.body["input"].as_array().unwrap().last().unwrap()["type"],
        "compaction_trigger"
    );
    native.reply.send(completed(json!([]))).unwrap();
    until(f.h.subscribe(), || !f.c.is_turn_active()).await;
    assert_eq!(f.c.status(), ConversationStatus::NeedsAttention);
    let id = f.c.id.clone();
    f.h.evict_idle(&id).unwrap();
    f.c = f.h.load(&id).unwrap();
    f.h.send(&id, "retry", "Retry.".into(), Settings::default())
        .unwrap();
    f.request()
        .await
        .reply
        .send(json!({"type":"error","error":{"code":"context_length_exceeded"}}).to_string())
        .unwrap();
    let compact = f.request().await;
    compact
        .reply
        .send(json!({"type":"error","error":{"code":"context_length_exceeded"}}).to_string())
        .unwrap();
    let reduced = f.request().await;
    assert!(
        reduced.body["input"].as_array().unwrap().len()
            < compact.body["input"].as_array().unwrap().len()
    );
    f.h.send(
        &f.c.id,
        "two",
        "Only the Rust files.".into(),
        Settings::default(),
    )
    .unwrap();
    reduced
        .reply
        .send(completed(
            json!([{"type":"compaction","encrypted_content":"opaque"}]),
        ))
        .unwrap();
    let retry = f.request().await;
    let input = retry.body["input"].as_array().unwrap();
    let messages: Vec<_> = input
        .iter()
        .filter(|v| v["type"] == "message" && v["role"] == "user")
        .map(|v| v["content"].as_str().unwrap())
        .collect();
    assert_eq!(
        messages,
        [
            "Run the task",
            "Read @notes.txt",
            "Stop editing and show the diff.",
            "Retry.",
            "Only the Rust files."
        ]
    );
    retry.reply.send(completed(json!([]))).unwrap();
    until(f.h.subscribe(), || !f.c.is_turn_active()).await;
}

#[tokio::test]
async fn attached_tagged_and_emitted_audio_survive_model_switches() -> Result<()> {
    use crate::models::{ASTRA, SOL};
    let mut f = Fixture::new().await;
    f.finish().await;
    let settings = Settings::default();
    let id = f.c.id.clone();
    let clip = crate::media::tests::wav_url();
    let tone = include_bytes!("../../../tests/fixtures/tone.wav");
    let source = f.dir.path().join("drop.WAV");
    std::fs::write(&source, tone)?;
    let attachment = crate::chat_attachment::ChatAttachment::import(
        &source,
        &f.h.store.root().join("attachments"),
    )?;
    std::fs::remove_file(source)?;
    let mut other = tone.to_vec();
    *other.last_mut().unwrap() ^= 0x3f;
    let tagged = f.dir.path().join("other.wav");
    std::fs::write(&tagged, &other)?;
    let mut message = crate::store::UserMessage::from("Compare with @other.wav");
    message.attachments.push(attachment);
    let send = |f: &Fixture, model, turn, message| -> Result<()> {
        f.h.edit(&id, |s| s.select_model(model, &settings))?;
        f.h.send(&id, turn, message, settings.clone())?;
        Ok(())
    };
    send(&f, ASTRA.id, "listen", message)?;
    let native = json!({"type":"input_audio","audio_url":clip});
    use base64::{Engine, engine::general_purpose::STANDARD};
    let tagged_audio = json!({"type":"input_audio","audio_url":format!("data:audio/wav;base64,{}", STANDARD.encode(&other))});
    fn attached(body: &Value) -> Vec<&Value> {
        body["input"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|item| item["role"] == "user")
            .flat_map(|item| item["content"].as_array().into_iter().flatten())
            .filter(|part| part["type"] == "input_audio")
            .collect()
    }
    let first = f.request().await;
    assert_eq!(attached(&first.body), [&native, &tagged_audio]);
    let js = format!("audio('{clip}'); audio({{path:'other.wav'}});");
    first.reply.send(completed(json!([call("clip", &js)])))?;
    fn clip_output(body: &Value) -> &[Value] {
        body["input"]
            .as_array()
            .unwrap()
            .iter()
            .find(|v| v["type"] == "custom_tool_call_output" && v["call_id"] == "clip")
            .unwrap()["output"]
            .as_array()
            .unwrap()
    }
    let check_emitted = |body: &Value| {
        let audio: Vec<_> = clip_output(body)
            .iter()
            .filter(|part| part["type"] == "input_audio")
            .collect();
        assert_eq!(audio, [&native, &tagged_audio]);
    };
    let next = f.request().await;
    check_emitted(&next.body);
    std::fs::remove_file(tagged)?;
    next.reply.send(completed(json!([])))?;
    f.settled().await;
    send(&f, SOL.id, "switch", "Continue.".into())?;
    let next = f.request().await;
    assert!(attached(&next.body).is_empty());
    let parts = clip_output(&next.body);
    assert!(!parts.iter().any(|p| p["type"] == "input_audio"));
    let saved = f.saved();
    let EntryKind::Tool { media, .. } = &saved.entries.by_id("clip").unwrap().kind else {
        panic!("expected tool output")
    };
    assert!(parts.iter().any(|p| {
        p["type"] == "input_text"
            && p["text"]
                .as_str()
                .unwrap()
                .contains(media[0].path.to_str().unwrap())
    }));
    next.reply.send(completed(json!([])))?;
    f.settled().await;
    send(&f, ASTRA.id, "return", "Check again.".into())?;
    let next = f.request().await;
    assert_eq!(attached(&next.body), [&native, &tagged_audio]);
    check_emitted(&next.body);
    next.reply.send(completed(json!([])))?;
    f.settled().await;
    Ok(())
}

#[tokio::test]
async fn deleting_a_session_stops_its_yielded_tool_without_recreating_the_session() {
    let mut f = Fixture::new().await;
    for name in ["started", "hold"] {
        crate::test_support::fifo(&f.dir.path().join(name));
    }
    let js = r#"await yield_control();
        text(await tools.exec_command({cmd:"printf x >started; cat hold >/dev/null",login:false,yield_time_ms:60000}));"#;
    f.request()
        .await
        .reply
        .send(completed(json!([call("background", js)])))
        .unwrap();
    f.finish().await;
    let started = f.dir.path().join("started");
    assert_eq!(
        tokio::task::spawn_blocking(move || std::fs::read(started))
            .await
            .unwrap()
            .unwrap(),
        b"x"
    );
    f.h.remove(&f.c.id).unwrap();
    f.settled().await;
    assert!(f.h.store.load().unwrap().1.is_empty());
    let report = crate::test_support::activity(&f.h.store);
    assert_eq!(report.performance.tools["exec_command"].stopped, 1);
}

#[tokio::test]
async fn next_turn_leaves_yielded_nested_tool_live_until_it_finishes() {
    let mut f = Fixture::new().await;
    crate::test_support::fifo(&f.dir.path().join("release"));
    let js = r#"await yield_control();
text(await tools.exec_command({cmd:"cat release >/dev/null; printf done",login:false,yield_time_ms:30000}));"#;
    f.request()
        .await
        .reply
        .send(completed(json!([call("bg", js)])))
        .unwrap();
    let nested = |s: &Session| {
        s.entries
            .iter()
            .find(|e| matches!(&e.kind, EntryKind::Tool{name,..} if name=="exec_command"))
            .cloned()
    };
    until(f.h.subscribe(), || nested(&f.c.snapshot()).is_some()).await;
    f.finish().await;
    f.h.send(
        &f.c.id,
        "follow",
        "Check progress".into(),
        Settings::default(),
    )
    .unwrap();
    let next = f.request().await;
    assert!(matches!(
        nested(&f.saved()).unwrap().kind,
        EntryKind::Tool {
            complete: false,
            ..
        }
    ));
    std::fs::write(f.dir.path().join("release"), "").unwrap();
    next.reply.send(completed(json!([]))).unwrap();
    f.settled().await;
    assert!(
        matches!(nested(&f.saved()).unwrap().kind, EntryKind::Tool{complete:true,failed:false,output,..} if output.ends_with("done"))
    );
    let report = crate::test_support::activity(&f.h.store);
    assert_eq!(report.performance.tools["exec_command"].calls, 1);
    assert_eq!(report.performance.turns.len(), 2);
    for turn in report.performance.turns {
        let spans = f.h.store.turn_timeline(&turn.id).unwrap();
        use crate::store::activity::{Outcome, SpanKind};
        let command = spans.iter().find(
            |span| matches!(&span.kind, SpanKind::Tool { name, .. } if name == "exec_command"),
        );
        let has_command = command.is_some();
        if let Some(command) = command {
            assert!(matches!(
                &command.kind,
                SpanKind::Tool {
                    parent: Some(parent),
                    outcome: Outcome::Completed,
                    ..
                } if parent == "bg"
            ));
            assert!(spans.iter().any(|span| matches!(
                &span.kind,
                SpanKind::Tool { call, name, .. } if call == "bg" && name == "exec"
            )));
        }
        assert_eq!(has_command, turn.anchor.as_deref() != Some("follow"));
    }
}

#[tokio::test]
async fn manual_compaction_is_exclusive_and_does_not_start_a_turn() {
    let mut f = Fixture::new().await;
    let id = f.c.id.clone();
    use crate::models::ASTRA;
    let mut settings = Settings::default();
    settings.models.get_mut(ASTRA.family).unwrap().effort = "high".into();
    assert!(f.h.compact(&id, &settings).is_err(), "a turn is active");
    assert!(
        f.h.edit_session_settings(&id, |s| s.fast = !s.fast)
            .is_err()
    );
    let activity = f.h.store.subscribe_activity();
    f.finish().await;
    assert!(activity.has_changed().unwrap());
    f.h.edit(&id, |s| {
        s.model = ASTRA.id.into();
        s.effort = "low".into();
        s.prepare_effort();
        s.effort = "unsupported".into();
        s.prepare_effort();
        s.fast = true;
    })
    .unwrap();
    let before = f.saved();
    let turn_output = f.c.view().turn_usage.output;

    f.h.compact(&id, &settings).unwrap();
    let request = f.request().await;
    assert_eq!(
        request.body["input"].as_array().unwrap().last().unwrap()["type"],
        "compaction_trigger"
    );
    assert!(!request.body.to_string().contains("/compact"));
    assert_eq!(request.body["model"], ASTRA.id);
    assert_eq!(request.body["reasoning"]["effort"], "high");
    assert_eq!(request.body["service_tier"], "priority");
    assert!(
        !request.body["input"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v["type"] == "configuration_update")
    );
    assert!(
        f.h.send(&id, "too-early", "Next task".into(), settings.clone())
            .is_err()
    );
    let compacted = json!({"type":"compaction","encrypted_content":"compacted fixture"});
    let db = rusqlite::Connection::open(f.h.store.root().join("sessions.sqlite3")).unwrap();
    db.execute_batch("BEGIN IMMEDIATE").unwrap();
    request.reply.send(completed(json!([compacted]))).unwrap();
    until(f.h.subscribe(), || {
        f.c.view().activity == Activity::Finishing
    })
    .await;
    f.h.stop(&id);
    assert_ne!(f.c.status(), ConversationStatus::Stopping);
    db.execute_batch("ROLLBACK").unwrap();
    until(f.h.subscribe(), || !f.c.is_turn_active()).await;

    let saved = f.saved();
    assert_eq!(saved.input[0]["content"], "Run the task");
    assert_eq!(saved.input[1], compacted);
    assert!(saved.usage.total_output > before.usage.total_output);
    let report = crate::test_support::activity(&f.h.store);
    assert_eq!(
        report.totals.compactions.output,
        saved.usage.total_output - before.usage.total_output
    );
    assert_eq!(
        report.totals.tokens.output,
        turn_output + report.totals.compactions.output
    );
    assert_eq!(report.totals.turns, 1);
    assert_eq!(f.c.view().turn_usage.output, turn_output);
    assert_eq!(saved.entries.len(), before.entries.len() + 1);
    assert!(
        before
            .entries
            .iter()
            .eq(saved.entries.iter().take(before.entries.len()))
    );
    assert!(matches!(
        saved.entries[before.entries.len()].kind,
        EntryKind::Notice
    ));
    assert!(
        f.requests.try_recv().is_err(),
        "no assistant response was requested"
    );
    f.h.send(&id, "after", "Next task".into(), settings)
        .unwrap();
    f.finish().await;
}

#[tokio::test]
async fn failed_manual_compaction_is_not_hidden_by_an_earlier_acknowledgement() {
    let mut f = Fixture::new().await;
    f.finish().await;
    let before = f.saved();
    f.h.edit(&f.c.id, |s| s.needs_attention = true).unwrap();
    let acknowledgement = f.h.attention(&f.c.id).unwrap();
    f.h.auth.logout().await.unwrap();
    f.h.compact(&f.c.id, &Settings::default()).unwrap();
    until(f.h.subscribe(), || !f.c.is_turn_active()).await;
    f.h.acknowledge_attention(acknowledgement).unwrap();

    let saved = f.saved();
    assert!(saved.needs_attention);
    assert!(saved.input.iter().eq(before.input.iter()));
    assert_eq!(f.c.status(), ConversationStatus::NeedsAttention);
}

#[tokio::test]
async fn stopping_manual_compaction_preserves_context_for_the_next_turn() {
    let mut f = Fixture::new().await;
    f.finish().await;
    let before = f.saved();
    f.h.compact(&f.c.id, &Settings::default()).unwrap();
    f.request()
        .await
        .reply
        .send(json!({"type":"error","error":{"code":"context_length_exceeded"}}).to_string())
        .unwrap();
    let _retry = f.request().await;
    f.h.stop(&f.c.id);
    until(f.h.subscribe(), || !f.c.is_turn_active()).await;
    assert_eq!(f.c.status(), ConversationStatus::Stopped);
    let saved = f.saved();
    assert!(saved.input.iter().eq(before.input.iter()));
    assert!(matches!(
        saved.entries[saved.entries.len() - 1].kind,
        EntryKind::Notice
    ));
    assert!(f.requests.try_recv().is_err());
    f.h.send(
        &f.c.id,
        "after-stop",
        "Continue".into(),
        Settings::default(),
    )
    .unwrap();
    f.finish().await;
}

#[tokio::test]
async fn calls_execute_before_response_completion_exclusively_and_commit_in_model_order() {
    let mut f = Fixture::new().await;
    let stream = f.request().await;
    let a = call(
        "a",
        &format!(
            "// @exec: {{\"yield_time_ms\":300000}}\nnotify('A started'); {HOLD} store('a_finished',true); text('A result');"
        ),
    );
    stream.reply.send(done(0, &a)).unwrap();
    poll_until(|| {
        f.saved()
            .pending_tool_outputs
            .iter()
            .any(|v| v["call_id"] == "a")
    })
    .await;
    assert!(result(&f.c.snapshot(), "a").is_none());
    let commentary = json!({"type":"message","id":"commentary","role":"assistant","content":[{"type":"output_text","text":"Still streaming"}]});
    let b = call("b", "text(load('a_finished')); text('B result');");
    stream
        .reply
        .send(format!(
            "{}{}{}",
            done(1, &commentary),
            done(2, &b),
            done(2, &b)
        ))
        .unwrap();
    poll_until(|| {
        f.saved()
            .in_progress_response
            .as_ref()
            .unwrap()
            .items
            .contains_key(&2)
    })
    .await;
    assert!(f.c.snapshot().entries.by_id("b").is_none());
    f.release_cell().await;
    poll_until(|| {
        f.saved()
            .in_progress_response
            .as_ref()
            .is_some_and(|progress| progress.results.len() == 2)
    })
    .await;
    assert!(
        result(&f.saved(), "b").unwrap().contains("true\nB result"),
        "B must observe A's completed work, not run alongside its invocation"
    );
    let output = json!([a, commentary, b]);
    stream.reply.send(completed(output.clone())).unwrap();
    let next = f.request().await;
    let input = next.body["input"].as_array().unwrap();
    assert_eq!(&input[2..5], output.as_array().unwrap());
    assert_eq!(input[5]["call_id"], "a");
    assert!(input[5]["output"].as_str().unwrap().contains("A result"));
    assert_eq!(input[6]["call_id"], "b");
    for id in ["a", "b"] {
        assert_eq!(
            f.c.snapshot()
                .entries
                .iter()
                .filter(|entry| entry.id == id)
                .count(),
            1
        );
    }
    next.reply.send(completed(json!([]))).unwrap();
    until(f.h.subscribe(), || !f.c.is_turn_active()).await;
    assert!(f.saved().in_progress_response.is_none());
    assert!(!f.saved().needs_attention);
}

#[tokio::test]
async fn missing_earlier_items_cannot_reverse_execution_order() {
    let mut f = Fixture::new().await;
    let stream = f.request().await;
    let a = call("a", "store('ordered', 'first call finished');");
    let b = call("b", "text(load('ordered'));");
    stream.reply.send(done(1, &b)).unwrap();
    poll_until(|| {
        f.saved()
            .in_progress_response
            .as_ref()
            .is_some_and(|progress| progress.items.contains_key(&1))
    })
    .await;
    assert!(f.c.snapshot().entries.by_id("b").is_none());
    stream.reply.send(completed(json!([a, b]))).unwrap();
    let next = f.request().await;
    assert!(
        result(&f.saved(), "b")
            .unwrap()
            .contains("first call finished")
    );
    assert_eq!(next.body["input"][4]["call_id"], "a");
    assert_eq!(next.body["input"][5]["call_id"], "b");
    let answer = json!({"type":"message","id":"answer","role":"assistant","content":[{"type":"output_text","text":"Done"}]});
    next.reply.send(done(0, &answer)).unwrap();
    poll_until(|| {
        f.saved()
            .in_progress_response
            .is_some_and(|p| p.items.get(&0) == Some(&answer))
    })
    .await;
    assert!(f.saved().in_progress_response.unwrap().results.is_empty());
    next.reply.send(completed(json!([answer]))).unwrap();
    until(f.h.subscribe(), || !f.c.is_turn_active()).await;
    assert!(!f.saved().needs_attention);
}

#[tokio::test]
async fn yielding_releases_the_invocation_slot_without_stopping_the_cell() {
    let mut f = Fixture::new().await;
    let stream = f.request().await;
    let a = call(
        "a",
        &format!("yield_control(); {HOLD} text('background finished');"),
    );
    let b = call("b", "text('second invocation finished');");
    stream
        .reply
        .send(format!("{}{}", done(0, &a), done(1, &b)))
        .unwrap();
    poll_until(|| {
        f.saved()
            .in_progress_response
            .as_ref()
            .is_some_and(|progress| progress.results.len() == 2)
    })
    .await;
    assert!(
        result(&f.saved(), "a")
            .unwrap()
            .contains("Script running with cell ID")
    );
    assert!(
        result(&f.saved(), "b")
            .unwrap()
            .contains("second invocation finished")
    );
    assert!(
        f.c.code.is_executing(),
        "yielded cell must still be running"
    );
    f.release_cell().await;
    f.c.code.settle_stopped_calls().await;
    assert!(!f.c.code.is_executing());
    stream.reply.send(completed(json!([a, b]))).unwrap();
    f.finish().await;
}

#[tokio::test]
async fn stream_failure_stop_and_invalid_completion_preserve_results_without_replaying_calls() {
    for failure in [
        "disconnect",
        "context-limit",
        "stop",
        "stop-after-completion",
        "changed-call",
    ] {
        let mut f = Fixture::new().await;
        let stream = f.request().await;
        std::fs::write(
            f.dir.path().join("buffered.png"),
            crate::media::tests::png(),
        )
        .unwrap();
        let a = call(
            "a",
            "text(await tools.exec_command({cmd:\"printf 'once\\n' >> effects; printf 'saved result'\",login:false}));",
        );
        stream.reply.send(done(0, &a)).unwrap();
        poll_until(|| {
            f.saved()
                .in_progress_response
                .as_ref()
                .is_some_and(|progress| progress.results.contains_key(&0))
        })
        .await;
        let expected = result(&f.saved(), "a").unwrap();
        assert!(expected.contains("saved result"));
        let b = call(
            "b",
            &format!(
                "// @exec: {{\"yield_time_ms\":300000}}\nimage(await tools.view_image({{path:'buffered.png'}})); text('partial recovery information'); notify('B started'); {HOLD} text('must not finish normally');"
            ),
        );
        stream.reply.send(done(1, &b)).unwrap();
        poll_until(|| {
            f.saved()
                .pending_tool_outputs
                .iter()
                .any(|v| v["call_id"] == "b")
        })
        .await;
        let c = call(
            "c",
            "text(await tools.exec_command({cmd:'touch forbidden',login:false}));",
        );
        stream.reply.send(format!("{}{}\n\n", done(2, &c), json!({"type":"response.custom_tool_call_input.delta","item_id":"partial","delta":"text('never execute partial input')"}))).unwrap();
        poll_until(|| {
            f.saved()
                .in_progress_response
                .as_ref()
                .unwrap()
                .items
                .contains_key(&2)
        })
        .await;
        let crash_checkpoint = f.saved();
        let mut completed_output = None;
        match failure {
            "disconnect" => {
                let notices_before =
                    f.c.snapshot()
                        .entries
                        .iter()
                        .filter(|e| matches!(e.kind, EntryKind::Notice))
                        .count();
                drop(stream);
                until(f.h.subscribe(), || {
                    f.c.snapshot()
                        .entries
                        .iter()
                        .filter(|e| matches!(e.kind, EntryKind::Notice))
                        .count()
                        > notices_before
                })
                .await;
                assert!(f.requests.try_recv().is_err());
                f.release_cell().await;
                let retry = f.request().await;
                assert!(retry.body.get("previous_response_id").is_none());
                let input = retry.body["input"].as_array().unwrap();
                assert!(input.iter().any(|i| i["call_id"] == "b"
                    && i["output"].to_string().contains("must not finish normally")));
                assert!(
                    input
                        .iter()
                        .any(|i| i["call_id"] == "c" && i.get("output").is_some())
                );
                retry.reply.send(completed(json!([]))).unwrap();
            }
            "context-limit" => stream
                .reply
                .send(format!(
                    "{}\n\n",
                    json!({"type":"error","error":{"code":"context_length_exceeded"}})
                ))
                .unwrap(),
            "stop" => f.h.stop(&f.c.id),
            "stop-after-completion" => {
                let reasoning = json!({"type":"reasoning","id":"late-reasoning","summary":[],"encrypted_content":"opaque-final-only-context"});
                stream
                    .reply
                    .send(completed(json!([a, b, c, reasoning])))
                    .unwrap();
                poll_until(|| f.saved().usage.total_output > 0).await;
                let checkpoint = f.saved();
                completed_output = Some(checkpoint.usage.total_output);
                assert_eq!(
                    checkpoint.in_progress_response.unwrap().items[&3],
                    reasoning
                );
                f.h.stop(&f.c.id);
            }
            "changed-call" => {
                let mut changed = a;
                changed["input"] = json!("text('different call')");
                stream
                    .reply
                    .send(completed(json!([changed, b, c])))
                    .unwrap();
            }
            _ => unreachable!(),
        }
        f.settled().await;
        assert_eq!(
            std::fs::read_to_string(f.dir.path().join("effects")).unwrap(),
            "once\n"
        );
        assert!(!f.dir.path().join("forbidden").exists());
        assert!(
            f.requests.try_recv().is_err(),
            "failed response must not be retried or compacted from a stale snapshot"
        );
        assert_eq!(result(&f.saved(), "a").unwrap(), expected);
        assert!(
            result(&f.saved(), "b")
                .unwrap()
                .contains("partial recovery information")
        );
        assert!(matches!(&f.saved().entries.by_id("b").unwrap().kind,
            EntryKind::Tool { media, failed, .. } if media.len() == 1 && *failed == (failure != "disconnect")));
        assert!(f.saved().in_progress_response.is_none());
        assert_eq!(
            f.saved().needs_attention,
            !matches!(failure, "stop" | "stop-after-completion" | "disconnect")
        );
        if let Some(output) = completed_output {
            assert_eq!(
                f.saved().usage.total_output,
                output,
                "completed response usage survives cancellation while tools are active"
            );
        }

        if failure == "disconnect" {
            f.h.store.save_session(&crash_checkpoint).unwrap();
        }
        let recovered = Harness::with_provider(
            f.h.store.clone(),
            vec![],
            Provider::fixture(f.h.store.clone(), f.endpoint.clone()),
        )
        .unwrap();
        let restored = recovered.load(&f.c.id).unwrap();
        let state = restored.snapshot();
        assert!(state.in_progress_response.is_none());
        assert_eq!(result(&state, "a").unwrap(), expected);
        for id in ["a", "b", "c"] {
            assert_eq!(
                state
                    .input
                    .iter()
                    .filter(|item| item["call_id"] == id && item.get("output").is_some())
                    .count(),
                1
            );
        }
        assert!(!state.input.iter().any(|item| item["id"] == "partial"));
        recovered.start(&restored.id, Settings::default()).unwrap();
        f.request().await.reply.send(completed(json!([]))).unwrap();
        until(recovered.subscribe(), || !restored.is_turn_active()).await;
        assert_eq!(
            std::fs::read_to_string(f.dir.path().join("effects")).unwrap(),
            "once\n"
        );
        assert!(!f.dir.path().join("forbidden").exists());
    }
}

#[tokio::test]
async fn dropped_partial_output_retries_from_history_until_stopped_or_exhausted() {
    for stop in [true, false] {
        let (tx, mut steps) = tokio::sync::mpsc::unbounded_channel();
        let mut f = Fixture::with_clock(crate::test_support::FixtureClock(Some(tx))).await;
        let first = f.request().await;
        let original = first.body["input"].clone();
        first.reply.send(json!({"type":"response.output_text.delta","item_id":"partial","delta":"unfinished sentence"}).to_string()).unwrap();
        drop(first);
        let (delay, advance) = steps.recv().await.unwrap();
        assert!(delay > Duration::ZERO);
        if stop {
            f.h.stop(&f.c.id);
        } else {
            let mut prev_delay = delay;
            advance.send(()).unwrap();
            for attempt in 0..MAX_RECOVERIES {
                if attempt > 0 {
                    let (delay, advance) = steps.recv().await.unwrap();
                    assert!(delay >= prev_delay);
                    prev_delay = delay;
                    advance.send(()).unwrap();
                }
                let retry = f.request().await;
                assert_eq!(retry.body["input"], original);
                assert!(retry.body.get("previous_response_id").is_none());
                if attempt + 1 == MAX_RECOVERIES {
                    retry.reply.send(json!({"type":"error","error":{"code":"websocket_connection_limit_reached"}}).to_string()).unwrap();
                }
                drop(retry);
            }
        }
        until(f.h.subscribe(), || !f.c.is_turn_active()).await;
        assert!(f.requests.try_recv().is_err());
        use crate::store::activity::Outcome;
        let report = crate::test_support::activity(&f.h.store);
        assert_eq!(report.performance.turns.len(), 1);
        assert_eq!(
            report.performance.turns[0].outcome,
            if stop {
                Outcome::Stopped
            } else {
                Outcome::Failed
            }
        );
        let saved = f.saved();
        assert_eq!(saved.needs_attention, !stop);
        if !stop {
            assert!(
                saved.entries.iter().any(|entry| matches!(&entry.kind,
                EntryKind::ProviderError { code } if code == "websocket_connection_limit_reached"))
            );
        }
        assert_eq!(
            f.c.status(),
            if stop {
                ConversationStatus::Stopped
            } else {
                ConversationStatus::NeedsAttention
            }
        );
        assert!(
            saved
                .entries
                .iter()
                .any(|e| matches!(e.kind, EntryKind::Notice)
                    && e.text.contains("unfinished sentence"))
        );
    }
}

#[tokio::test]
async fn steering_checkpoints_new_rows_and_stop_saves_later_text() {
    let mut f = Fixture::new().await;
    let request = f.request().await;
    let reply = f.c.view().entries.len();
    for (submission, prompt, delta) in [
        ("steer", "Review instead", "Partial answer"),
        ("again", "Check parsing", " with details"),
    ] {
        let (ready, prepared) = tokio::sync::oneshot::channel();
        let (release, wait) = std::sync::mpsc::channel();
        let c = f.c.clone();
        let write = tokio::task::spawn_blocking(move || {
            let gate = std::cell::Cell::new(Some((ready, wait)));
            c.writer(Priority::Foreground)
                .commit(Checkpoint::Save, |s| {
                    s.accept_submission_at(submission.into(), prompt.into(), true, 123, None);
                    if let Some((ready, wait)) = gate.take() {
                        ready.send(()).unwrap();
                        wait.recv().unwrap();
                    }
                })
        });
        prepared.await.unwrap();
        request
            .reply
            .send(
                json!({
                    "type":"response.output_text.delta","item_id":"answer","delta":delta
                })
                .to_string(),
            )
            .unwrap();
        until(f.h.subscribe(), || {
            f.c.view()
                .entries
                .by_id("answer")
                .is_some_and(|e| e.text.ends_with(delta))
        })
        .await;
        let streaming = f.c.view();
        assert!(streaming.entries.by_id(submission).is_none());
        release.send(()).unwrap();
        write.await.unwrap().unwrap();
        let saved = f.saved();
        assert_eq!(saved.entries[reply].text, "Partial answer");
        assert_eq!(saved.entries[reply + 1].id, "steer");
        if submission == "steer" {
            assert_eq!(saved.pending_submissions, ["steer"]);
            assert_eq!(saved.entries, f.c.view().entries);
        } else {
            assert_eq!(saved.entries[reply + 2].id, "again");
            assert_eq!(saved.pending_submissions, ["steer", "again"]);
            assert_eq!(
                f.c.view().entries[reply].text,
                "Partial answer with details"
            );
        }
    }
    f.h.stop(&f.c.id);
    f.settled().await;
    let saved = f.saved();
    assert_eq!(saved.entries[reply].text, "Partial answer with details");
    assert_eq!(saved.pending_submissions, ["steer", "again"]);
    assert_eq!(saved.entries, f.c.view().entries);
}

#[tokio::test]
async fn restart_during_stop_does_not_hold_admission_waiting_for_final_save() {
    for (saving_draft, stop_again) in [(true, false), (true, true), (false, false), (false, true)] {
        let mut f = Fixture::new().await;
        let _old_request = f.request().await;
        let db = rusqlite::Connection::open(f.h.store.root().join("sessions.sqlite3")).unwrap();
        db.execute_batch("BEGIN IMMEDIATE").unwrap();
        let draft_save = if saving_draft {
            let h = f.h.clone();
            let id = f.c.id.clone();
            let task = tokio::task::spawn_blocking(move || {
                h.edit_background(&id, |s| s.set_draft("later draft".into()))
            });
            until(f.h.subscribe(), || !f.c.view().draft.text.is_empty()).await;
            Some(task)
        } else {
            None
        };
        f.h.stop(&f.c.id);
        if !saving_draft {
            until(f.h.subscribe(), || {
                f.c.view().activity == Activity::Finishing
            })
            .await;
        }
        let stopped = f.c.view();
        if saving_draft {
            assert_eq!(stopped.status, ConversationStatus::Stopping);
            assert!(f.saved().draft.text.is_empty());
        } else {
            assert_eq!(stopped.status, ConversationStatus::Stopped);
        }
        assert!(f.saved().interrupted, "final checkpoint is still blocked");
        f.h.start(&f.c.id, Settings::default()).unwrap();
        if stop_again {
            f.h.stop(&f.c.id);
        }
        db.execute_batch("ROLLBACK").unwrap();
        if let Some(task) = draft_save {
            task.await.unwrap().unwrap();
        }
        if !stop_again {
            let next = f.request().await;
            let running = f.c.view();
            assert_eq!(running.activity, Activity::Running);
            assert!(running.interrupted);
            assert_eq!(stopped.interrupted, saving_draft);
            next.reply.send(completed(json!([]))).unwrap();
        }
        f.settled().await;
        assert_eq!(f.c.view().activity, Activity::Idle);
        let saved = f.saved();
        assert!(!saved.interrupted);
        if saving_draft {
            assert_eq!(saved.draft.text, "later draft");
        }
        assert!(
            f.requests.try_recv().is_err(),
            "Stop must cancel an armed restart"
        );
    }
}

#[tokio::test]
async fn panel_stop_wait_leaves_yielded_cell_and_its_unread_output_intact() {
    use crate::code_mode::ToolStop;
    let mut f = Fixture::new().await;
    let stream = f.request().await;
    let owner = call(
        "owner",
        &format!(
            "await yield_control(); {HOLD} text('unread after yield'); notify('buffered'); await new Promise(() => {{}});"
        ),
    );
    stream.reply.send(done(0, &owner)).unwrap();
    poll_until(|| result(&f.saved(), "owner").is_some()).await;
    let original = result(&f.saved(), "owner").unwrap();
    let session = f.saved();
    let EntryKind::Tool {
        cell_id: Some(cell),
        ..
    } = &session.entries.by_id("owner").unwrap().kind
    else {
        panic!("yielded cell")
    };
    let wait = |id: &str| {
        json!({"type":"function_call", "id":format!("item-{id}"), "call_id":id, "name":"wait",
        "arguments": json!({"cell_id": cell, "yield_time_ms":300000}).to_string(), "status":"completed"})
    };
    f.release_cell().await;
    until(f.h.subscribe(), || {
        f.c.snapshot()
            .pending_tool_outputs
            .iter()
            .any(|v| v["output"] == "buffered")
    })
    .await;
    let first = wait("just-waiting");
    stream.reply.send(done(1, &first)).unwrap();
    until(f.h.subscribe(), || {
        f.c.tool_stop_state("just-waiting") == Some(ToolStop::Available)
    })
    .await;
    f.c.stop_tool("just-waiting");
    poll_until(|| result(&f.saved(), "just-waiting").is_some()).await;
    let report = crate::test_support::activity(&f.h.store);
    assert_eq!(report.performance.tools["wait"].stopped, 1);
    assert_eq!(report.performance.tools["wait"].failed, 0);
    assert!(result(&f.saved(), "just-waiting").unwrap().contains(cell));
    assert_eq!(f.c.tool_stop_state("owner"), Some(ToolStop::Available));
    f.c.stop_tool("owner");
    until(f.h.subscribe(), || f.c.tool_stop_state("owner").is_none()).await;
    poll_until(|| {
        matches!(
            f.saved().entries.by_id("owner").unwrap().kind,
            EntryKind::Tool {
                command_status: Some(crate::shell::CommandStatus::Interrupted),
                ..
            }
        )
    })
    .await;
    let collect = wait("collect");
    stream
        .reply
        .send(completed(json!([owner, first, collect])))
        .unwrap();
    f.finish().await;
    assert_eq!(result(&f.saved(), "owner").unwrap(), original);
    let last = result(&f.saved(), "collect").unwrap();
    assert!(
        last.contains("unread after yield") && last.contains("terminated"),
        "{last}"
    );
}

#[tokio::test]
async fn panel_stop_shell_poll_then_yielded_command_preserves_output_and_sibling() {
    use crate::{code_mode::ToolStop, shell::CommandStatus};
    let mut f = Fixture::new().await;
    let stream = f.request().await;
    for name in ["go", "ready", "release", "hold"] {
        crate::test_support::fifo(&f.dir.path().join(name));
    }
    let outer = call(
        "outer",
        r#"
const cmd = await tools.exec_command({cmd:"cat go >/dev/null; printf 'unread bytes'; printf x >ready; cat hold >/dev/null",login:false,yield_time_ms:0});
const id = cmd.session_id;
const [poll,sibling] = await Promise.allSettled([
    tools.write_stdin({session_id:id, yield_time_ms:300000}),
    tools.exec_command({cmd:"cat release >/dev/null; printf 'sibling finished'",login:false,yield_time_ms:300000})
]);
text(String(poll.reason)); text(sibling.value.output);
text((await tools.write_stdin({session_id:id,yield_time_ms:300000})).output);
"#,
    );
    stream.reply.send(done(0, &outer)).unwrap();
    poll_until(|| {
        f.saved()
            .entries
            .iter()
            .filter(|entry| {
                matches!(
                    &entry.kind,
                    EntryKind::Tool {
                        parent: Some(_),
                        ..
                    }
                )
            })
            .count()
            == 3
    })
    .await;
    let session = f.saved();
    let entry = |name: &str, needle: &str| {
        session.entries.iter().find(|e| matches!(&e.kind, EntryKind::Tool {name:n, input,..} if n == name && input.contains(needle))).unwrap().id.clone()
    };
    let command = entry("exec_command", "unread bytes");
    let poll = entry("write_stdin", "session_id");
    let sibling = entry("exec_command", "sibling finished");
    let original = result(&session, &command).unwrap();
    std::fs::write(f.dir.path().join("go"), "").unwrap();
    assert_eq!(std::fs::read(f.dir.path().join("ready")).unwrap(), b"x");
    f.c.stop_tool(&poll);
    poll_until(|| result(&f.saved(), &poll).is_some()).await;
    assert!(matches!(
        &f.saved().entries.by_id(&poll).unwrap().kind,
        EntryKind::Tool { failed: true, .. }
    ));
    assert_eq!(f.c.tool_stop_state(&command), Some(ToolStop::Available));
    f.c.stop_tool(&command);
    poll_until(|| {
        matches!(
            &f.saved().entries.by_id(&command).unwrap().kind,
            EntryKind::Tool {
                command_status: Some(CommandStatus::Interrupted),
                ..
            }
        )
    })
    .await;
    assert_eq!(result(&f.saved(), &command).unwrap(), original);
    assert_eq!(f.c.tool_stop_state(&sibling), Some(ToolStop::Available));
    std::fs::write(f.dir.path().join("release"), "").unwrap();
    stream.reply.send(completed(json!([outer]))).unwrap();
    f.finish().await;
    let out = result(&f.saved(), "outer").unwrap();
    assert!(
        out.contains("sibling finished") && out.contains("unread bytes"),
        "{out}"
    );
    assert_eq!(f.c.tool_stop_state(&command), None);
}
