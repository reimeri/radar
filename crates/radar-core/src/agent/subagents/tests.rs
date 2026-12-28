use super::*;
use crate::test_support::{StreamingRequest as Request, until};
use tokio::sync::mpsc;
struct Fixture {
    _dir: tempfile::TempDir,
    h: Arc<Harness>,
    parent: String,
    requests: mpsc::UnboundedReceiver<Request>,
    server: tokio::task::JoinHandle<()>,
}
impl Drop for Fixture {
    fn drop(&mut self) {
        self.h.stop_all();
        self.server.abort();
    }
}
impl Fixture {
    async fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("AGENTS.md"),
            "Project rule: preserve the sapphire invariant.",
        )
        .unwrap();
        let store = crate::test_support::authenticated_store(dir.path().join("state"));
        let (endpoint, requests, server) = crate::test_support::streaming_server().await;
        let provider = Provider::fixture(store.clone(), endpoint);
        let h = Harness::with_provider(store.clone(), vec![], provider).unwrap();
        let mut session = Session::new(dir.path().into(), &Settings::default());
        session.accept("PRIVATE PARENT CONTEXT".into());
        session.consume_pending();
        let parent = session.id.clone();
        store.save_session(&session).unwrap();
        h.insert(session);
        Self {
            _dir: dir,
            h,
            parent,
            requests,
            server,
        }
    }
    async fn request(&mut self) -> Request {
        self.requests.recv().await.unwrap()
    }
    fn spawn(&self, profile: Profile, session: Option<String>, request: &str) -> Result<RunInfo> {
        self.h.spawn_subagent(
            &self.parent,
            Spawn {
                profile: Some(profile),
                task: format!("Inspect {request}"),
                title: Some(request.into()),
                session_id: session,
            },
            request,
            &CancellationToken::new(),
        )
    }
    async fn wait(&self, ids: Vec<String>, timeout: u64) -> Value {
        Self::wait_on(self.h.clone(), self.parent.clone(), ids, timeout).await
    }
    async fn wait_on(h: Arc<Harness>, parent: String, ids: Vec<String>, timeout: u64) -> Value {
        let result = tokio::task::spawn_blocking(move || {
            h.wait_subagent(
                &parent,
                Wait {
                    run_ids: ids,
                    timeout_ms: Some(timeout),
                },
                &CancellationToken::new(),
            )
        })
        .await
        .unwrap()
        .unwrap();
        serde_json::from_str(&result).unwrap()
    }
}
async fn assert_tool_capabilities(
    f: &Fixture,
    session: &str,
    request: &Value,
    required: &[&str],
    forbidden: &[&str],
) {
    let tools = request["tools"].as_array().unwrap();
    let exec = tools.iter().find(|tool| tool["name"] == "exec").unwrap();
    assert_eq!(exec["type"], "custom");
    assert_eq!(exec["format"]["definition"], crate::code_mode::GRAMMAR);
    let description = exec["description"].as_str().unwrap();
    assert!(request.get("instructions").is_none());
    assert_eq!(request["input"][0]["role"], "developer");
    let c = f.h.get(session).unwrap();
    let output = tokio::task::spawn_blocking(move || {
        c.code.exec(
            "text({names:Object.keys(tools), definitions:ALL_TOOLS});",
            "inspect-catalog",
            &CancellationToken::new(),
        )
    })
    .await
    .unwrap()
    .unwrap();
    let runtime: Value =
        serde_json::from_str(output.strip_prefix("Script completed\nOutput:\n").unwrap()).unwrap();
    let names = runtime["names"].as_array().unwrap();
    let actual: std::collections::BTreeSet<_> =
        names.iter().map(|name| name.as_str().unwrap()).collect();
    let definitions = runtime["definitions"].as_array().unwrap();
    let documented: std::collections::BTreeSet<_> = definitions
        .iter()
        .map(|tool| tool["name"].as_str().unwrap())
        .collect();
    assert_eq!(
        definitions.len(),
        documented.len(),
        "definitions must be unique"
    );
    assert_eq!(
        documented, actual,
        "ALL_TOOLS must describe every callable tool"
    );
    let main = session == f.parent;
    assert_eq!(description.contains("sound__"), main);
    assert_eq!(actual.contains("sound__generate_audio"), main);
    let video = main
        && crate::models::model(request["model"].as_str().unwrap())
            .unwrap()
            .audio_input;
    assert_eq!(description.contains("video_understanding__"), video);
    assert_eq!(actual.contains("video_understanding__video_view"), video);
    for tool in definitions {
        let name = tool["name"].as_str().unwrap();
        if name.starts_with("sound__") || name.starts_with("video_understanding__") {
            assert!(main && !description.contains(name));
        } else {
            assert!(description.contains(name));
        }
        assert!(tool["input_schema"].is_object());
        assert!(tool["output_schema"].is_object());
    }
    for name in required {
        assert!(actual.contains(name), "missing required tool: {name}");
    }
    for name in forbidden {
        assert!(!actual.contains(name), "forbidden tool exposed: {name}");
        assert!(
            !description.contains(&format!("{name}(")),
            "unavailable tool advertised: {name}"
        );
    }
}
fn answer(text: &str) -> String {
    crate::test_support::completed(
        json!([{"type":"message","id":id(),"phase":"final_answer","content":[{"type":"output_text","text":text}]}]),
    )
}

#[tokio::test]
async fn child_reasoning_drops_do_not_warn_or_suppress_the_parent() -> Result<()> {
    let mut f = Fixture::new().await;
    let run = f.spawn(Profile::Explore, None, "inspect")?;
    let reply = |reason: &str| {
        let mut event: Value = serde_json::from_str(&answer("Finished")).unwrap();
        event["response"]["input_transformations"] =
            json!([{"type":"reasoning","action":"removed","id":"rs_shared","reason":reason}]);
        event.to_string()
    };
    f.request().await.reply.send(reply("child_reason"))?;
    let parent = f.request().await;
    assert_eq!(parent.body["prompt_cache_key"], f.parent);
    assert!(!parent.body.to_string().contains("child_reason"));
    parent.reply.send(reply("parent_reason"))?;
    until(f.h.subscribe(), || {
        !f.h.get(&f.parent).unwrap().is_turn_active()
    })
    .await;
    for (session, reason) in [
        (&run.session_id, "child_reason"),
        (&f.parent, "parent_reason"),
    ] {
        let saved = f.h.store.load_session(session)?;
        let drops: Vec<_> = saved
            .entries
            .iter()
            .filter_map(|e| match &e.kind {
                EntryKind::ReasoningDrops { items } => Some(items.clone()),
                _ => None,
            })
            .collect();
        assert_eq!(
            drops,
            vec![vec![crate::store::ReasoningDrop {
                id: Some("rs_shared".into()),
                reason: Some(reason.into()),
            }]]
        );
    }
    Ok(())
}

#[tokio::test]
async fn child_activity_tracks_streamed_reasoning_and_message_text() {
    let mut f = Fixture::new().await;
    let run = f
        .spawn(Profile::Explore, None, "streaming activity")
        .unwrap();
    let request = f.request().await;
    let child = f.h.get(&run.session_id).unwrap();
    assert_eq!(child.status(), ConversationStatus::Thinking);

    let commentary = json!({"type":"message","phase":"commentary","id":"commentary",
        "content":[{"type":"output_text","text":"Here is my update"}]});
    for (event, entry_id, text, expected) in [
        (
            "response.reasoning_summary_text.delta",
            "reasoning-1",
            "Inspecting",
            ConversationStatus::Thinking,
        ),
        (
            "response.output_text.delta",
            "commentary",
            "Here is my update",
            ConversationStatus::Writing("commentary".into()),
        ),
        (
            "response.reasoning_summary_text.delta",
            "reasoning-2",
            "Checking again",
            ConversationStatus::Thinking,
        ),
        (
            "response.refusal.delta",
            "answer",
            "Unable",
            ConversationStatus::Writing("answer".into()),
        ),
    ] {
        request
            .reply
            .send(format!(
                "{}\n\n",
                json!({"type": event, "item_id": entry_id, "summary_index": 0, "delta": text})
            ))
            .unwrap();
        until(f.h.subscribe(), || {
            child.snapshot().entries.by_id(entry_id).is_some()
        })
        .await;
        assert_eq!(child.status(), expected);
        if entry_id == "commentary" {
            request.reply.send(json!({"type":"response.output_item.done", "output_index":0, "item":commentary}).to_string()).unwrap();
            until(f.h.subscribe(), || {
                child.status() == ConversationStatus::Thinking
            })
            .await;
            assert_eq!(child.snapshot().entries.by_id(entry_id).unwrap().text, text);
        }
        assert!(child.is_running());
    }
    let refusal = "Unable to provide that information.";
    request.reply.send(crate::test_support::completed(json!([commentary, {"type":"message","id":"answer","content":[{"type":"refusal","refusal":refusal}]}]))).unwrap();
    until(f.h.subscribe(), || !child.is_running()).await;
    assert_eq!(child.status(), ConversationStatus::Completed);
    until(f.h.subscribe(), || f.h.active_children(&f.parent) == 0).await;
    assert_eq!(
        f.wait(vec![run.run_id], 0).await["runs"][0]["final_response"],
        refusal
    );
    let saved = f.h.store.load_session(&child.id).unwrap();
    let reply = saved.entries.by_id("answer").unwrap();
    assert_eq!(reply.text, refusal);
    assert!(matches!(reply.kind, EntryKind::Reply { final_at: Some(_) }));
}

#[tokio::test]
async fn pending_question_prevents_completion_notification_across_a_new_main_turn() {
    let mut f = Fixture::new().await;
    let c = f.h.get(&f.parent).unwrap();
    let worker = c.clone();
    tokio::task::spawn_blocking(move || worker.code.exec(
        "text(await tools.ask_user_async({questions:[{id:'answer',question:'Private question',kind:'text'}]}));",
        "post", &CancellationToken::new(),
    )).await.unwrap().unwrap();
    let request = c.snapshot().async_questions[0].id.clone();
    f.h.start(&f.parent, Settings::default()).unwrap();
    f.request()
        .await
        .reply
        .send(answer("Main response ended, but input is still needed"))
        .unwrap();
    until(f.h.subscribe(), || !c.is_turn_active()).await;
    let events = f.h.take_notifications();
    assert_eq!(events.len(), 1);
    assert_eq!(
        events[0].kind,
        super::super::notifications::Kind::Question(request.clone())
    );
    assert!(f.h.notification_is_current(&events[0]));
    assert!(!c.snapshot().unchecked_completion);
    assert!(
        !f.h.store
            .load_session(&f.parent)
            .unwrap()
            .unchecked_completion
    );
    f.h.dismiss_question(&f.parent, &request).unwrap();
    assert!(!f.h.notification_is_current(&events[0]));
    assert!(
        f.h.take_notifications().is_empty(),
        "dismissal must not replay a past completion"
    );
}

#[tokio::test]
async fn both_child_profiles_have_web_search_and_workspace_skill_metadata() {
    let mut f = Fixture::new().await;
    let dir = f._dir.path().join(".agents/skills/audit");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("SKILL.md"),
        "---\nname: audit\ndescription: Inspect test coverage\n---\nBody for selected skill only.",
    )
    .unwrap();
    let mut pending = vec![];
    for profile in [Profile::Explore, Profile::Review] {
        let child = f.spawn(profile, None, profile.label()).unwrap();
        let request = f.request().await;
        assert_tool_capabilities(
            &f,
            &child.session_id,
            &request.body,
            &["exec_command", "web__run"],
            &[
                "spawn_subagent",
                "wait_subagent",
                "list_subagents",
                "ask_user_async",
                "browser",
                "apply_patch",
                "image_gen__imagegen",
            ],
        )
        .await;
        let input = request.body["input"].as_array().unwrap();
        assert!(!input[0].to_string().contains("Inspect test coverage"));
        assert!(input[1..].iter().any(|item| item["role"] == "developer"
            && item.to_string().contains("Inspect test coverage")));
        assert!(
            !request
                .body
                .to_string()
                .contains("Body for selected skill only.")
        );
        pending.push(request);
    }
}

#[tokio::test]
async fn parallel_children_isolate_context_wake_parent_and_resume_with_stable_results() {
    let mut f = Fixture::new().await;
    let c = f.h.get(&f.parent).unwrap();
    let script = r#"
const child = await tools.spawn_subagent({type:'explore',task:'\nTrace the sapphire invariant\nReview boundaries'});
const listed = (await tools.list_subagents({})).find(run => run.run_id === child.run_id);
text(listed.session_id);
"#;
    let out = tokio::task::spawn_blocking(move || {
        c.code
            .exec_output(script, "outer", &CancellationToken::new())
    })
    .await
    .unwrap()
    .unwrap();
    assert!(!out.failed, "{}", out.summary());
    let explore = f.h.subagent_runs(&f.parent).pop().unwrap();
    assert!(
        matches!(out.parts.last(), Some(crate::media::Part::InputText {text}) if text == &explore.session_id)
    );
    assert_eq!(explore.title, "Trace the sapphire invariant");
    let explore_request = f.request().await;
    assert_eq!(
        explore_request.body["model"],
        Profile::Explore.defaults().model
    );
    assert_eq!(
        explore_request.body["reasoning"]["effort"],
        Profile::Explore.defaults().effort
    );
    assert!(
        !explore_request
            .body
            .to_string()
            .contains("PRIVATE PARENT CONTEXT")
    );
    let input = explore_request.body["input"].as_array().unwrap();
    for expected in [
        "Trace the sapphire invariant\nReview boundaries",
        "Project rule: preserve the sapphire invariant.",
    ] {
        assert!(input.iter().any(|item| {
            item["role"] == "user"
                && item["content"]
                    .as_str()
                    .is_some_and(|s| s.contains(expected))
        }));
    }
    let review = f.spawn(Profile::Review, None, "review").unwrap();
    let review_request = f.request().await;
    assert_eq!(
        review_request.body["model"],
        Profile::Review.defaults().model
    );
    assert_eq!(
        review_request.body["reasoning"]["effort"],
        Profile::Review.defaults().effort
    );
    assert_eq!(f.h.active_children(&f.parent), 2);
    assert_eq!(
        f.wait(vec![explore.run_id.clone(), review.run_id.clone()], 0)
            .await["runs"][0]["status"],
        "running"
    );
    assert!(
        f.spawn(Profile::Explore, Some(explore.session_id.clone()), "busy")
            .is_err()
    );
    f.h.send(
        &f.parent,
        "parallel-parent",
        "Continue main work".into(),
        Settings::default(),
    )
    .unwrap();
    let main = f.request().await;
    assert_tool_capabilities(
        &f,
        &f.parent,
        &main.body,
        &[
            "exec_command",
            "apply_patch",
            "ask_user_async",
            "spawn_subagent",
            "wait_subagent",
            "list_subagents",
        ],
        &[],
    )
    .await;
    assert_eq!(main.body["prompt_cache_key"], f.parent);
    main.reply
        .send(answer("Main work finished while children run"))
        .unwrap();
    until(f.h.subscribe(), || {
        !f.h.get(&f.parent).unwrap().is_executing()
    })
    .await;
    let after_main = crate::test_support::activity(&f.h.store)
        .totals
        .tokens
        .output;
    assert!(after_main > 0);
    assert!(
        f.h.take_notifications().is_empty(),
        "main is waiting for children, not finished"
    );
    assert!(!f.h.get(&f.parent).unwrap().snapshot().unchecked_completion);
    explore_request.reply.send(crate::test_support::completed(json!([
        {"type":"message","id":"progress","phase":"commentary","content":[{"type":"output_text","text":"intermediate secret"}]},
        {"type":"message","id":"final","phase":"final_answer","content":[{"type":"output_text","text":"Final sapphire finding"}]}
    ]))).unwrap();
    let wake = f.request().await;
    let explore_output =
        f.h.store
            .load_session(&explore.session_id)
            .unwrap()
            .usage
            .total_output;
    assert!(explore_output > 0);
    let report = crate::test_support::activity(&f.h.store);
    assert_eq!(
        report.totals.tokens.output,
        after_main + explore_output,
        "one main response and one child response; waking the parent does not recount the child"
    );
    assert_eq!(wake.body["prompt_cache_key"], f.parent);
    assert_eq!(report.subagents.tokens.output, explore_output);
    assert_eq!(report.totals.prompts, 1);
    assert_eq!(report.subagents.prompts, 0);
    assert!(wake.body["input"].to_string().contains(&explore.run_id));
    assert!(
        !wake.body["input"]
            .to_string()
            .contains("Final sapphire finding")
    );
    wake.reply.send(crate::test_support::completed(json!([{"type":"custom_tool_call","call_id":"retrieve","name":"exec","input":format!("text((await tools.wait_subagent({{run_ids:[{:?}]}})).runs[0].final_response);",explore.run_id)}]))).unwrap();
    let acknowledged = f.request().await;
    assert!(
        acknowledged.body["input"]
            .to_string()
            .contains("Final sapphire finding")
    );
    assert!(
        !acknowledged.body["input"]
            .to_string()
            .contains("intermediate secret")
    );
    acknowledged.reply.send(answer("Acknowledged")).unwrap();
    until(f.h.subscribe(), || {
        !f.h.get(&f.parent).unwrap().is_executing()
    })
    .await;
    assert!(
        f.h.take_notifications().is_empty(),
        "child completion and intermediate parent wake must not notify"
    );
    assert!(!f.h.get(&f.parent).unwrap().snapshot().unchecked_completion);
    assert!(
        !f.h.get(&explore.session_id)
            .unwrap()
            .snapshot()
            .unchecked_completion
    );
    let result = f
        .wait(vec![explore.run_id.clone(), review.run_id.clone()], 0)
        .await;
    assert_eq!(
        result["runs"][0]["final_response"],
        "Final sapphire finding"
    );
    assert_eq!(result["runs"][1]["status"], "running");
    let mut catalog = f.h.store.load_catalog().unwrap();
    let follow_up = SubagentSettings {
        model: crate::models::ASTRA.id.into(),
        effort: "low".into(),
        fast: true,
    };
    catalog
        .settings
        .subagents
        .insert(Profile::Explore, follow_up.clone());
    f.h.store.save_catalog(&catalog).unwrap();
    assert!(
        f.spawn(
            Profile::Review,
            Some(explore.session_id.clone()),
            "wrong-profile"
        )
        .is_err()
    );
    let spawn = |input: Value| {
        f.h.subagent_tool(
            &f.parent,
            "spawn_subagent",
            &input.to_string(),
            "follow-up",
            &CancellationToken::new(),
        )
    };
    assert!(spawn(json!({"task":"Inspect follow-up"})).is_err());
    let resumed: RunInfo = serde_json::from_str(
        &spawn(json!({
            "session_id":explore.session_id, "task":"Inspect follow-up"
        }))
        .unwrap(),
    )
    .unwrap();
    assert_eq!(resumed.profile, explore.profile);
    assert_eq!(resumed.session_id, explore.session_id);
    assert_ne!(resumed.run_id, explore.run_id);
    let continuation = f.request().await;
    assert_eq!(resumed.configuration, follow_up);
    assert_eq!(continuation.body["model"], follow_up.model);
    assert_eq!(continuation.body["reasoning"]["effort"], follow_up.effort);
    assert_eq!(continuation.body["service_tier"], "priority");
    assert!(
        continuation.body["input"]
            .to_string()
            .contains("Final sapphire finding")
    );
    assert!(
        continuation.body["input"]
            .to_string()
            .contains("Inspect follow-up")
    );
    assert!(
        !continuation.body["input"]
            .to_string()
            .contains("PRIVATE PARENT CONTEXT")
    );
    assert_eq!(
        f.wait(vec![explore.run_id.clone()], 0).await["runs"][0]["final_response"],
        "Final sapphire finding"
    );
    let nested = f.h.spawn_subagent(
        &review.session_id,
        Spawn {
            profile: Some(Profile::Explore),
            task: "nested".into(),
            title: None,
            session_id: None,
        },
        "nested",
        &CancellationToken::new(),
    );
    assert!(nested.is_err());
    f.h.stop(&f.parent);
    until(f.h.subscribe(), || f.h.active_children(&f.parent) == 0).await;
    let cancelled = &f.wait(vec![review.run_id], 0).await["runs"][0];
    assert_eq!(cancelled["status"], "cancelled");
    assert!(cancelled.get("final_response").is_none());
    until(f.h.subscribe(), || {
        f.h.all().iter().all(|c| !c.is_executing())
    })
    .await;
    assert!(
        f.requests.try_recv().is_err(),
        "explicit Stop must not restart parent"
    );
    drop((continuation, review_request));
}

#[tokio::test]
async fn concurrent_capacity_is_per_parent_and_single_child_stop_wakes_only_its_parent() {
    let mut f = Fixture::new().await;
    let capacity = 3;
    let mut catalog = f.h.store.load_catalog().unwrap();
    catalog.settings.max_concurrent_subagents = std::num::NonZeroUsize::new(capacity).unwrap();
    f.h.store.save_catalog(&catalog).unwrap();
    let mut tasks = vec![];
    for n in 0..capacity + 2 {
        let h = f.h.clone();
        let parent = f.parent.clone();
        tasks.push(tokio::task::spawn_blocking(move || {
            h.spawn_subagent(
                &parent,
                Spawn {
                    profile: Some(Profile::Explore),
                    task: format!("Task {n}"),
                    title: None,
                    session_id: None,
                },
                &format!("request-{n}"),
                &CancellationToken::new(),
            )
        }));
    }
    let mut accepted = vec![];
    for task in tasks {
        if let Ok(run) = task.await.unwrap() {
            accepted.push(run);
        }
    }
    assert_eq!(accepted.len(), capacity);
    assert_eq!(f.h.active_children(&f.parent), capacity);
    let mut held = vec![];
    for _ in 0..capacity {
        held.push(f.request().await);
    }
    let other = Session::new(f._dir.path().into(), &Settings::default());
    let other_id = other.id.clone();
    f.h.store.save_session(&other).unwrap();
    f.h.insert(other);
    let independent =
        f.h.spawn_subagent(
            &other_id,
            Spawn {
                profile: Some(Profile::Review),
                task: "Independent child".into(),
                title: None,
                session_id: None,
            },
            "independent",
            &CancellationToken::new(),
        )
        .unwrap();
    let independent_request = f.request().await;
    f.h.stop(&accepted[0].session_id);
    let wake = f.request().await;
    assert_eq!(wake.body["prompt_cache_key"], f.parent);
    assert!(wake.body["input"].to_string().contains(&accepted[0].run_id));
    assert_eq!(
        f.wait(vec![accepted[0].run_id.clone()], 0).await["runs"][0]["status"],
        "cancelled"
    );
    wake.reply
        .send(answer("Child cancellation acknowledged"))
        .unwrap();
    assert_eq!(f.h.active_children(&other_id), 1);
    assert_eq!(f.h.active_children(&f.parent), capacity - 1);
    assert!(f.h.remove(&f.parent).is_err());
    f.h.stop(&f.parent);
    until(f.h.subscribe(), || {
        f.h.active_children(&f.parent) == 0 && !f.h.get(&f.parent).unwrap().is_executing()
    })
    .await;
    assert_eq!(f.h.active_children(&other_id), 1);
    independent_request
        .reply
        .send(answer("Independent result"))
        .unwrap();
    let other_wake = f.request().await;
    assert_eq!(other_wake.body["prompt_cache_key"], other_id);
    other_wake
        .reply
        .send(answer("Other parent acknowledged"))
        .unwrap();
    until(f.h.subscribe(), || {
        f.h.all().iter().all(|c| !c.is_executing())
    })
    .await;
    assert!(
        f.h.spawn_subagent(
            &other_id,
            Spawn {
                profile: None,
                task: "Wrong owner".into(),
                title: None,
                session_id: Some(accepted[0].session_id.clone())
            },
            "foreign",
            &CancellationToken::new()
        )
        .is_err()
    );
    f.h.remove(&f.parent).unwrap();
    assert!(f.h.store.load_session(&f.parent).is_err());
    for run in accepted {
        assert!(f.h.store.load_session(&run.session_id).is_err());
    }
    assert!(f.h.store.load_session(&independent.session_id).is_ok());
    assert!(f.requests.try_recv().is_err());
}

#[tokio::test]
async fn project_deletion_is_atomic_includes_children_and_preserves_other_projects() {
    let mut f = Fixture::new().await;
    let project = f.h.load(&f.parent).unwrap().snapshot().project;
    let checkout = project.join("managed-checkout");
    std::fs::create_dir(&checkout).unwrap();
    let mut catalog = crate::store::Catalog::default();
    catalog
        .worktree_origins
        .insert(checkout.clone(), project.clone());
    let second = Session::new(checkout.clone(), &Settings::default());
    let second_id = second.id.clone();
    f.h.store.save_session(&second).unwrap();
    f.h.insert(second);
    let other = Session::new(project.join("other-project"), &Settings::default());
    catalog.projects.push(crate::store::Project {
        path: other.project.clone(),
        display_name: None,
        favorite: false,
        stashed: false,
    });
    catalog
        .worktree_origins
        .insert(other.project.clone(), project.clone());
    let other_id = other.id.clone();
    f.h.store.save_session(&other).unwrap();
    f.h.insert(other);

    let child = f
        .spawn(Profile::Explore, None, "delete project fixture")
        .unwrap();
    let _request = f.request().await;
    assert!(
        f.h.remove_project(&project, &catalog)
            .unwrap_err()
            .is::<RecoveryHint>()
    );
    for id in [&f.parent, &second_id, &child.session_id, &other_id] {
        assert!(f.h.store.load_session(id).is_ok());
    }
    f.h.stop(&f.parent);
    until(f.h.subscribe(), || {
        f.h.all().iter().all(|c| !c.is_executing())
    })
    .await;
    let background = f.h.get(&second_id).unwrap();
    let execution = background.clone();
    tokio::task::spawn_blocking(move || {
        execution.code.exec(
            r#"await yield_control(); await new Promise(() => {});"#,
            "background",
            &CancellationToken::new(),
        )
    })
    .await
    .unwrap()
    .unwrap();
    assert!(!background.is_running());
    assert!(background.is_executing());
    assert!(f.h.remove_project(&project, &catalog).is_err());
    assert!(
        background.is_executing(),
        "refusal must not cancel outstanding work"
    );
    f.h.stop(&second_id);
    background.code.settle_stopped_calls().await;
    background.code.shell().settled().await;
    assert!(!background.is_executing());
    crate::test_support::fifo(&checkout.join("release-shell"));
    let execution = background.clone();
    tokio::task::spawn_blocking(move || {
        crate::test_support::start_yielded_command(
            &execution.code,
            "cat release-shell >/dev/null; printf done",
            false,
        );
    })
    .await
    .unwrap();
    assert!(!background.is_running());
    assert!(background.is_executing());
    assert!(f.h.remove_project(&project, &catalog).is_err());
    assert!(background.is_executing());
    std::fs::write(checkout.join("release-shell"), "").unwrap();
    background.code.settle_stopped_calls().await;
    background.code.shell().settled().await;
    assert!(!background.is_executing());
    assert!(
        background.code.has_work(),
        "completed, unread shell output is retained but must not block deletion"
    );
    f.h.remove_project(&project, &catalog).unwrap();
    for id in [&f.parent, &second_id, &child.session_id] {
        assert!(f.h.get(id).is_none());
        assert!(f.h.store.load_session(id).is_err());
    }
    assert!(f.h.subagent_runs(&f.parent).is_empty());
    let (_, summaries, _) = f.h.store.load().unwrap();
    assert_eq!(
        summaries.iter().map(|s| &s.id).collect::<Vec<_>>(),
        vec![&other_id]
    );
    f.h.remove_project(&project, &catalog).unwrap();
    assert!(f.h.store.load_session(&other_id).is_ok());
}

#[tokio::test]
async fn wait_preserves_oversized_result_without_a_budget_argument() {
    let mut f = Fixture::new().await;
    let run = f.spawn(Profile::Explore, None, "large result").unwrap();
    let response = format!(
        "begin:{}:end",
        "λ".repeat(crate::output::character_budget(
            crate::output::DEFAULT_OUTPUT_TOKENS
        ))
    );
    f.request().await.reply.send(answer(&response)).unwrap();
    until(f.h.subscribe(), || f.h.active_children(&f.parent) == 0).await;
    let result = f.wait(vec![run.run_id.clone()], 0).await;
    assert_eq!(
        result["runs"][0],
        json!({
            "run_id":run.run_id,"session_id":run.session_id,"status":"completed"
        })
    );
    assert_eq!(result["output_reason"], "budget");
    let saved = std::fs::read(result["output_file"].as_str().unwrap()).unwrap();
    assert_eq!(result["output_bytes"], saved.len());
    assert_eq!(
        crate::test_support::saved_output(result["notice"].as_str().unwrap()),
        saved
    );
    assert_eq!(
        serde_json::from_slice::<Value>(&saved).unwrap(),
        json!({
            "runs": [{"run_id": run.run_id, "session_id": run.session_id,
                      "status": "completed", "final_response": response}]
        })
    );
}

#[test]
fn older_assignments_do_not_change_latest_child_status() {
    let mut coordinator = RunIndex::default();
    let mut old = RunInfo {
        configuration: Profile::Review.defaults(),
        run_id: "old".into(),
        session_id: "child".into(),
        parent_id: "parent".into(),
        request_id: "first".into(),
        profile: Profile::Review,
        title: "first".into(),
        status: RunStatus::Failed,
        assignment: 1,
        started: 0,
        finished: Some(1),
        notified: false,
        attention_acknowledged: false,
    };
    let latest = RunInfo {
        run_id: "latest".into(),
        assignment: 2,
        status: RunStatus::Running,
        finished: None,
        ..old.clone()
    };
    coordinator.record(latest.clone());
    coordinator.record(old.clone());
    assert_eq!(
        coordinator.status("parent"),
        ChildStatus {
            running: 1,
            needs_attention: false
        }
    );
    let sibling = RunInfo {
        run_id: "sibling".into(),
        session_id: "second child".into(),
        ..old.clone()
    };
    coordinator.record(sibling);
    old.attention_acknowledged = true;
    coordinator.record(old);
    coordinator.record(RunInfo {
        status: RunStatus::Completed,
        ..latest
    });
    assert_eq!(
        coordinator.status("parent"),
        ChildStatus {
            running: 0,
            needs_attention: true
        }
    );
    assert_eq!(coordinator.latest_runs("parent").len(), 2);
    assert!(
        coordinator
            .run("parent", "old")
            .unwrap()
            .attention_acknowledged
    );
}

#[tokio::test]
async fn attention_acknowledges_existing_child_failures_without_losing_results_or_new_alerts() {
    let mut f = Fixture::new().await;
    let first = f.spawn(Profile::Explore, None, "first failure").unwrap();
    let first_request = f.request().await;
    let second = f.spawn(Profile::Review, None, "later failure").unwrap();
    let second_request = f.request().await;
    assert!(f.h.attention(&first.session_id).is_none());
    let failure = |message| {
        format!(
            "{}\n\n",
            json!({"type":"response.failed","response":{"status":"failed","error":{"message":message}}})
        )
    };
    first_request
        .reply
        .send(failure("First flagged request"))
        .unwrap();
    let wake = f.request().await;
    wake.reply.send(answer("Observed first failure")).unwrap();
    until(f.h.subscribe(), || {
        !f.h.get(&first.session_id).unwrap().is_executing()
            && !f.h.get(&f.parent).unwrap().is_executing()
    })
    .await;
    let original = f.wait(vec![first.run_id.clone()], 0).await;
    assert_eq!(original["runs"][0]["status"], "failed");
    assert!(
        original["runs"][0]["error"]
            .as_str()
            .unwrap()
            .contains("First flagged request")
    );
    assert!(f.h.child_statuses()[&f.parent].needs_attention);

    let seen = f.h.attention(&f.parent).unwrap();
    second_request.reply.send(failure("Newer failure")).unwrap();
    let wake = f.request().await;
    wake.reply.send(answer("Observed second failure")).unwrap();
    until(f.h.subscribe(), || {
        f.h.all().iter().all(|c| !c.is_executing())
    })
    .await;
    f.h.acknowledge_attention(seen).unwrap();
    assert!(
        f.h.subagent_run(&f.parent, RunKey::Id(&first.run_id))
            .unwrap()
            .unwrap()
            .attention_acknowledged
    );
    assert!(
        !f.h.subagent_run(&f.parent, RunKey::Id(&second.run_id))
            .unwrap()
            .unwrap()
            .attention_acknowledged
    );
    assert!(f.h.child_statuses()[&f.parent].needs_attention);
    f.h.acknowledge_attention(f.h.attention(&f.parent).unwrap())
        .unwrap();
    assert!(!f.h.child_statuses()[&f.parent].needs_attention);
    f.h.flush().unwrap();
    assert_eq!(f.wait(vec![first.run_id.clone()], 0).await, original);
    let (reloaded, _) = RunIndex::load(&f.h.store).unwrap();
    for id in [&first.run_id, &second.run_id] {
        assert!(reloaded.run(&f.parent, id).unwrap().attention_acknowledged);
        assert_eq!(
            reloaded.run(&f.parent, id).unwrap().status,
            RunStatus::Failed
        );
        assert!(reloaded.run(&f.parent, id).unwrap().notified);
    }
}

#[tokio::test]
async fn simultaneous_completion_and_failure_merge_with_user_steering_without_partial_results() {
    let mut f = Fixture::new().await;
    let explore = f.spawn(Profile::Explore, None, "explore").unwrap();
    let first = f.request().await;
    let review = f.spawn(Profile::Review, None, "review").unwrap();
    let second = f.request().await;
    f.h.send(
        &f.parent,
        "parent-work",
        "Work in parallel".into(),
        Settings::default(),
    )
    .unwrap();
    let parent = f.request().await;
    first.reply.send(format!("{}\n\n{}\n\n",
        json!({"type":"response.output_text.delta","item_id":"partial","delta":"Never return this partial answer"}),
        json!({"type":"response.failed","response":{"status":"failed","error":{"message":"Fixture failure"}}})
    )).unwrap();
    second.reply.send(answer("")).unwrap();
    until(f.h.subscribe(), || f.h.active_children(&f.parent) == 0).await;
    f.h.send(
        &f.parent,
        "steering",
        "User steering takes precedence".into(),
        Settings::default(),
    )
    .unwrap();
    assert!(
        f.requests.try_recv().is_err(),
        "completion must not start overlapping parent requests"
    );
    let queued = f.h.load(&f.parent).unwrap().snapshot();
    assert!(matches!(
        queued.entries.by_id("parent-work").unwrap().kind,
        EntryKind::User {
            steering: false,
            ..
        }
    ));
    assert!(matches!(
        queued.entries.by_id("steering").unwrap().kind,
        EntryKind::User { steering: true, .. }
    ));
    parent.reply.send(answer("Reached boundary")).unwrap();
    let next = f.request().await;
    assert!(matches!(
        f.h.store
            .load_session(&f.parent)
            .unwrap()
            .entries
            .by_id("steering")
            .unwrap()
            .kind,
        EntryKind::User {
            steering: false,
            ..
        }
    ));
    let input = next.body["input"].to_string();
    assert!(input.contains(&explore.run_id) && input.contains(&review.run_id));
    assert!(input.contains("User steering takes precedence"));
    next.reply
        .send(answer("Acknowledged both results and steering"))
        .unwrap();
    until(f.h.subscribe(), || {
        f.h.all().iter().all(|c| !c.is_executing())
    })
    .await;
    assert!(f.requests.try_recv().is_err());
    let saved = f.h.store.load_session(&f.parent).unwrap();
    let final_replies: Vec<_> = saved
        .entries
        .iter()
        .filter(|entry| matches!(entry.kind, EntryKind::Reply { final_at: Some(_) }))
        .map(|entry| entry.text.as_str())
        .collect();
    assert_eq!(
        final_replies,
        ["Acknowledged both results and steering"],
        "the answer before queued steering was consumed was not the final reply"
    );
    let results = f.wait(vec![explore.run_id, review.run_id], 0).await;
    assert_eq!(results["runs"][0]["status"], "failed");
    assert!(results["runs"][0].get("final_response").is_none());
    assert!(
        !results
            .to_string()
            .contains("Never return this partial answer")
    );
    assert_eq!(results["runs"][1]["final_response"], "");
}

#[test]
fn restart_keeps_history_cold_but_addressable_and_acknowledgeable() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path().into()).unwrap();
    let parent = Session::new(dir.path().into(), &Settings::default());
    let mut child = Session::new(dir.path().into(), &Settings::default());
    child.child = Some(Child {
        parent_id: parent.id.clone(),
        profile: Profile::Review,
    });
    for session in [&parent, &child] {
        store.save_session(session).unwrap();
    }
    for n in (1..=32).rev() {
        let status = match n {
            2 => RunStatus::Running,
            3 => RunStatus::Failed,
            _ => RunStatus::Completed,
        };
        let run = RunInfo {
            run_id: format!("run-{n}"),
            session_id: child.id.clone(),
            parent_id: parent.id.clone(),
            request_id: format!("request-{n}"),
            profile: Profile::Review,
            configuration: Profile::Review.defaults(),
            title: format!("Task {n}"),
            status,
            assignment: n,
            started: 0,
            finished: (n != 2).then_some(1),
            notified: n != 2,
            attention_acknowledged: false,
        };
        store
            .db
            .foreground()
            .execute(
                "INSERT INTO subagent_runs
            (id,parent,session,request,metadata,result) VALUES (?1,?2,?3,?4,?5,?6)",
                params![
                    run.run_id,
                    parent.id,
                    child.id,
                    run.request_id,
                    serde_json::to_string(&run).unwrap(),
                    (status == RunStatus::Completed).then(|| format!("Finding {n}"))
                ],
            )
            .unwrap();
    }
    let h = Harness::new(store.clone(), store.load().unwrap().1).unwrap();
    assert!(h.startup_warnings.is_empty());
    assert_eq!(h.subagent_runs(&parent.id)[0].run_id, "run-32");
    assert_eq!(h.child_statuses()[&parent.id], ChildStatus::default());
    let lookup = |key| h.subagent_run(&parent.id, key).unwrap().unwrap();
    assert_eq!(lookup(RunKey::Id("run-2")).status, RunStatus::Interrupted);
    assert!(
        h.resident_subagent(&parent.id, RunKey::Id("run-3"))
            .is_none()
    );
    let results = h
        .wait_subagent(
            &parent.id,
            Wait {
                run_ids: vec!["run-1".into(), "run-2".into()],
                timeout_ms: Some(0),
            },
            &CancellationToken::new(),
        )
        .unwrap();
    let results: Value = serde_json::from_str(&results).unwrap();
    assert_eq!(results["runs"][0]["final_response"], "Finding 1");
    assert_eq!(results["runs"][1]["status"], "interrupted");
    let replay = h
        .subagent_tool(
            &parent.id,
            "spawn_subagent",
            r#"{"type":"review","task":"Do not run twice"}"#,
            "request-1",
            &CancellationToken::new(),
        )
        .unwrap();
    assert_eq!(
        serde_json::from_str::<RunInfo>(&replay).unwrap().run_id,
        "run-1"
    );
    for key in [RunKey::Id("run-1"), RunKey::Request("request-1")] {
        assert!(h.subagent_run(&child.id, key).unwrap().is_none());
        assert!(h.resident_subagent(&parent.id, key).is_none());
    }
    let seen = h.attention(&child.id).unwrap();
    let later = RunInfo {
        run_id: "later".into(),
        request_id: "later".into(),
        assignment: 33,
        status: RunStatus::Failed,
        ..lookup(RunKey::Id("run-32"))
    };
    store
        .save_session_transaction(
            Some(&child),
            &child,
            crate::store::Checkpoint::StartRun(&later),
            &[],
            Priority::Foreground,
        )
        .unwrap();
    h.run_index().record(later);
    h.acknowledge_attention(seen).unwrap();
    assert!(lookup(RunKey::Id("run-3")).attention_acknowledged);
    assert!(!lookup(RunKey::Id("later")).attention_acknowledged);
    assert!(h.attention(&parent.id).is_some());
    assert!(h.child_statuses()[&parent.id].needs_attention);
    h.flush().unwrap();
    h.flush().unwrap();
    let notices = store.load_session(&parent.id).unwrap().subagent_notices;
    assert_eq!(notices.len(), 1);
    assert!(notices[0].contains("run-2"));
    assert!(lookup(RunKey::Id("run-2")).notified);
    assert!(
        h.resident_subagent(&parent.id, RunKey::Id("run-2"))
            .is_none()
    );
}

#[tokio::test]
async fn restart_retains_results_and_interrupts_unfinished_work_without_waking_parent() {
    let mut f = Fixture::new().await;
    let run = f.spawn(Profile::Review, None, "unfinished").unwrap();
    let request = f.request().await;
    let parent_before_stop = f.h.store.load_session(&f.parent).unwrap();
    f.h.stop_all();
    until(f.h.subscribe(), || {
        f.h.all().iter().all(|c| !c.is_executing())
    })
    .await;
    f.h.store.save_session(&parent_before_stop).unwrap();
    f.h.store
        .db
        .foreground()
        .execute(
            "UPDATE subagent_runs SET metadata=?2,result=NULL,error=NULL WHERE id=?1",
            params![run.run_id, serde_json::to_string(&run).unwrap()],
        )
        .unwrap();
    let (endpoint, mut requests, server) = crate::test_support::ws_server(vec![(
        200,
        answer("Recovered parent acknowledges interruption"),
    )])
    .await;
    let recovered = Harness::with_provider(
        f.h.store.clone(),
        f.h.store.load().unwrap().1,
        Provider::fixture(f.h.store.clone(), endpoint),
    )
    .unwrap();
    let info = recovered.subagent_runs(&f.parent).pop().unwrap();
    assert_eq!(info.status, RunStatus::Interrupted);
    assert!(recovered.all().is_empty());
    let out = Fixture::wait_on(recovered.clone(), f.parent.clone(), vec![run.run_id], 0).await;
    assert_eq!(out["runs"][0]["status"], "interrupted");
    assert!(out["runs"][0].get("final_response").is_none());
    assert!(
        recovered
            .load(&f.parent)
            .unwrap()
            .snapshot()
            .subagent_notices
            .is_empty()
    );
    recovered
        .send(
            &f.parent,
            "resume-parent",
            "What happened?".into(),
            Settings::default(),
        )
        .unwrap();
    until(recovered.subscribe(), || {
        !recovered.get(&f.parent).unwrap().is_executing()
    })
    .await;
    let parent = recovered.load(&f.parent).unwrap().snapshot();
    assert!(
        parent
            .entries
            .iter()
            .any(|e| matches!(e.kind, EntryKind::Notice)
                && e.text.contains(&info.run_id)
                && e.text.contains(RunStatus::Interrupted.label()))
    );
    assert_eq!(recovered.active_children(&f.parent), 0);
    server.await.unwrap();
    let request_body = requests.recv().await.unwrap();
    assert!(request_body.contains("What happened?"));
    recovered.stop_all();
    drop(request);
}
