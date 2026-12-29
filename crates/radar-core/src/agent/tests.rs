use super::*;
#[test]
#[ignore = "requires packaged CEF; run just browser-smoke"]
fn native_browser_tool_returns_session_media() {
    let dir = tempfile::tempdir().unwrap();
    let h = Harness::new(Store::open(dir.path().join("state")).unwrap(), vec![]).unwrap();
    let c = h.insert(Session::new(dir.path().into(), &Settings::default()));
    let out = c.code.exec_output(
        r#"// @exec: {"yield_time_ms":30000}
const v = await tools.browser({action:'viewport', width:391, height:843});
await tools.browser({action:'wait', url:'about:blank'});
const shot = await tools.browser({action:'screenshot'});
const ax = await tools.browser({action:'inspect'});
const measured = await tools.browser({action:'evaluate', expression:'({url:location.href,width:innerWidth})'});
if (!ax.nodes.some(n=>n.role==='document') || shot.width!==v.width || shot.height!==843 ||
measured.value.width!==shot.width || measured.value.url!==shot.url) throw Error('Unexpected browser result');
image(shot);"#, "browser-tool", &CancellationToken::new()).unwrap();
    assert_eq!(out.media().len(), 1, "{}", out.summary());
    assert!(out.media()[0].path.is_file());
    assert!(c.snapshot().entries.iter().any(|entry| matches!(&entry.kind,
        EntryKind::Tool { name,input,complete:true,failed:false,.. } if name=="browser" &&
          serde_json::from_str::<Value>(input).unwrap()["expression"] == "({url:location.href,width:innerWidth})")));
    h.browser.shutdown().unwrap();
}

#[tokio::test]
async fn selected_skill_is_user_content_and_catalog_changes_append_after_reload() -> Result<()> {
    use crate::test_support::{authenticated_store, completed, streaming_server, until};
    let tmp = tempfile::tempdir()?;
    let dir = tmp.path().join(".agents/skills/release");
    std::fs::create_dir_all(&dir)?;
    let skill_file = dir.join("SKILL.md");
    std::fs::write(
        &skill_file,
        "---\nname: release\ndescription: Prepare a release\n---\nFirst workflow revision",
    )?;
    let mention = format!(
        "[$release](<skill://{}>)",
        reqwest::Url::from_file_path(&skill_file).unwrap().path()
    );
    let store = authenticated_store(tmp.path().join("state"));
    let (url, mut requests, server) = streaming_server().await;
    let h = Harness::with_provider(store.clone(), vec![], Provider::fixture(store, url))?;
    let settings = Settings::default();
    let mut session = Session::new(tmp.path().into(), &settings);
    session.rename("Release fixture".into());
    let id = session.id.clone();
    h.send_new(
        session,
        "first",
        "Use $project/release/release".into(),
        settings.clone(),
    )?;
    let req = requests.recv().await.unwrap();
    let prefix = req.body["input"].as_array().unwrap().clone();
    assert_eq!(prefix[0]["role"], "developer");
    assert!(!prefix[0].to_string().contains("Prepare a release"));
    assert_eq!(prefix[1]["role"], "developer");
    assert!(
        prefix[1]["content"]
            .as_str()
            .unwrap()
            .contains("Prepare a release")
    );
    assert!(!prefix[1].to_string().contains("First workflow revision"));
    assert_eq!(prefix[2]["role"], "user");
    assert_eq!(prefix[2]["content"][0]["text"], format!("Use {mention}"));
    assert!(
        prefix[2]["content"][1]["text"]
            .as_str()
            .unwrap()
            .contains("First workflow revision")
    );
    req.reply.send(completed(json!([]))).unwrap();
    until(h.subscribe(), || !h.get(&id).unwrap().is_turn_active()).await;
    h.evict_inactive()?;
    let saved = h.store.load_session(&id)?;
    assert_eq!(saved.entries[0].text, "Use $project/release/release");
    assert_eq!(
        saved.fork("first", &settings)?.draft.text,
        "Use $project/release/release"
    );
    std::fs::write(
        &skill_file,
        "---\nname: release\ndescription: Updated release checklist\n---\nNew workflow body",
    )?;
    h.send(&id, "second", "Continue".into(), settings)?;
    let req = requests.recv().await.unwrap();
    let input = req.body["input"].as_array().unwrap();
    assert!(input.starts_with(&prefix));
    let suffix = &input[prefix.len()..];
    assert_eq!(suffix[0]["role"], "developer");
    assert!(
        suffix[0]["content"]
            .as_str()
            .unwrap()
            .contains("Updated release checklist")
    );
    assert_eq!(suffix[1]["content"], "Continue");
    assert!(!req.body.to_string().contains("New workflow body"));
    req.reply.send(completed(json!([]))).unwrap();
    until(h.subscribe(), || !h.get(&id).unwrap().is_turn_active()).await;
    h.edit(&id, |s| {
        s.usage.input = Settings::default().context_limit(&s.model)
    })?;
    h.send(&id, "third", "Now use $release".into(), Settings::default())?;
    let req = requests.recv().await.unwrap();
    assert_eq!(
        req.body["input"].as_array().unwrap().last().unwrap()["type"],
        "compaction_trigger"
    );
    req.reply
        .send(completed(
            json!([{"type":"compaction","encrypted_content":"opaque"}]),
        ))
        .unwrap();
    let req = requests.recv().await.unwrap();
    let fresh = req.body["input"].as_array().unwrap();
    assert!(fresh.iter().any(|item| item["role"] == "developer"
        && item.to_string().contains("Updated release checklist")));
    let latest = fresh.last().unwrap();
    assert_eq!(latest["role"], "user");
    assert_eq!(latest["content"][0]["text"], format!("Now use {mention}"));
    assert_eq!(latest["content"][1]["type"], "input_text");
    assert!(
        latest["content"][1]["text"]
            .as_str()
            .unwrap()
            .contains("New workflow body")
    );
    req.reply.send(completed(json!([]))).unwrap();
    until(h.subscribe(), || !h.get(&id).unwrap().is_turn_active()).await;
    server.abort();
    Ok(())
}

#[tokio::test]
async fn project_guidance_changes_append_and_compaction_keeps_only_the_current_version() {
    use crate::test_support::{authenticated_store, completed, streaming_server, until};
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("AGENTS.md");
    let store = authenticated_store(dir.path().join("state"));
    let (url, mut requests, server) = streaming_server().await;
    let h = Harness::with_provider(store.clone(), vec![], Provider::fixture(store, url)).unwrap();
    let settings = Settings::default();
    let mut session = Session::new(dir.path().into(), &settings);
    session.rename("Guidance fixture".into());
    let id = session.id.clone();
    h.insert(session);

    let mut previous = Vec::new();
    for (step, (file, expect_update)) in [
        (Some("Use sapphire."), true),
        (Some("Use sapphire."), false),
        (Some("Use amber."), true),
        (None, true),
        (None, false),
    ]
    .into_iter()
    .enumerate()
    {
        if let Some(text) = file {
            std::fs::write(&path, text).unwrap();
        } else if path.exists() {
            std::fs::remove_file(&path).unwrap();
        }
        if step == 2 {
            h.edit(&id, |s| s.usage.input = settings.context_limit(&s.model))
                .unwrap();
        }
        let submission = format!("turn-{step}");
        h.send(
            &id,
            &submission,
            submission.clone().into(),
            settings.clone(),
        )
        .unwrap();
        let request = requests.recv().await.unwrap();
        let input = request.body["input"].as_array().unwrap();
        assert_eq!(input[0]["role"], "developer");
        assert!(!input[0].to_string().contains("Use sapphire."));
        assert!(input.starts_with(&previous));
        let start = previous.len().max(1);
        let mut suffix = &input[start..];
        if expect_update {
            assert_eq!(suffix[0]["role"], "user");
            let content = suffix[0]["content"].as_str().unwrap();
            if let Some(text) = file {
                assert!(content.contains(text));
            } else {
                assert!(!content.is_empty());
                assert!(!content.contains("Use amber."));
            }
            suffix = &suffix[1..];
        }
        assert_eq!(suffix[0]["content"], submission);
        let response = json!({"type":"message","role":"assistant","phase":if step == 1 { "commentary" } else { "final_answer" },"content":[{"type":"output_text","text":format!("step {step}")}]});
        if step == 2 {
            assert_eq!(suffix.len(), 2);
            assert_eq!(suffix[1]["type"], "compaction_trigger");
            let compact = json!({"type":"compaction", "encrypted_content":"opaque"});
            request.reply.send(completed(json!([compact]))).unwrap();
            let next = requests.recv().await.unwrap();
            previous = next.body["input"].as_array().unwrap().clone();
            assert_eq!(previous[0], input[0]);
            assert!(previous.contains(&compact));
            let serialized = serde_json::to_string(&previous).unwrap();
            assert!(serialized.contains("Use amber."));
            assert!(!serialized.contains("Use sapphire."));
            let turn1 = previous
                .iter()
                .position(|item| item["content"] == "turn-1")
                .expect("unanswered turn-1 preserved across compaction");
            let turn2 = previous
                .iter()
                .position(|item| item["content"] == "turn-2")
                .expect("current turn-2 preserved across compaction");
            assert!(turn1 < turn2);
            next.reply.send(completed(json!([response]))).unwrap();
        } else {
            assert_eq!(suffix.len(), 1);
            previous = input.clone();
            request.reply.send(completed(json!([response]))).unwrap();
        }
        previous.push(response);
        until(h.subscribe(), || !h.get(&id).unwrap().is_turn_active()).await;
        h.evict_inactive().unwrap();
    }
    server.abort();
}

#[tokio::test]
async fn effort_changes_chain_and_survive_replay_and_compaction() -> Result<()> {
    use crate::models::{LUNA, SOL};
    use crate::test_support::{authenticated_store, completed, streaming_server, until};
    let dir = tempfile::tempdir()?;
    let store = authenticated_store(dir.path().join("state"));
    let (url, mut requests, server) = streaming_server().await;
    let h = Harness::with_provider(store.clone(), vec![], Provider::fixture(store, url))?;
    let mut settings = Settings {
        model: SOL.id.into(),
        compact_percent: 75,
        ..Settings::default()
    };
    settings.models.get_mut(LUNA.family).unwrap().context_limit = Some(20_000);
    settings.models.get_mut(SOL.family).unwrap().context_limit = Some(50_000);
    let mut s = Session::new(dir.path().into(), &settings);
    s.rename("Effort fixture".into());
    s.model = LUNA.id.into();
    s.effort = "low".into();
    let id = h.insert(s).id.clone();
    let update = json!({"type":"configuration_update","reasoning":{"effort":"none"}});
    let compact = json!({"type":"compaction","encrypted_content":"opaque"});
    let user =
        |turn: usize| json!({"type":"message","role":"user","content":format!("turn {turn}")});
    let answer = |turn: usize| json!({"type":"message","role":"assistant","content":[{"type":"output_text","text":format!("Answer {turn}")}]});
    let response = |turn: usize, output_tokens: u64| {
        json!({
            "type":"response.completed", "response":{
                "status":"completed","id":format!("response-{turn}"),"output":[answer(turn)],
                "usage":{"input_tokens":14_700,"output_tokens":output_tokens}
            }
        })
        .to_string()
    };
    for turn in 0..4 {
        let msg = format!("turn {turn}");
        if turn == 1 {
            h.edit(&id, |s| s.effort = "none".into())?;
        } else if turn == 2 {
            h.evict_inactive()?;
        } else if turn == 3 {
            h.edit(&id, |s| {
                s.model = SOL.id.into();
                s.effort = "high".into();
            })?;
        }
        h.send(&id, &msg, msg.clone().into(), settings.clone())?;
        let req = requests.recv().await.unwrap();
        let input = req.body["input"].as_array().unwrap();
        assert_eq!(
            req.body["reasoning"]["effort"],
            if turn == 3 { "high" } else { "low" }
        );
        match turn {
            0 => {
                assert_eq!(input.len(), 2);
                assert_eq!(input[1]["content"], msg);
                req.reply.send(response(turn, 299))?;
            }
            1 => {
                assert_eq!(req.body["previous_response_id"], "response-0");
                assert_eq!(
                    input,
                    &[
                        update.clone(),
                        json!({"type":"message","role":"user","content":msg})
                    ]
                );
                req.reply.send(response(turn, 300))?;
            }
            2 => {
                assert!(req.body.get("previous_response_id").is_none());
                assert_eq!(input.len(), 8);
                assert_eq!(input[1]["content"], "turn 0");
                assert_eq!(input[2], answer(0));
                assert_eq!(input[3], update);
                assert_eq!(input[4]["content"], "turn 1");
                assert_eq!(input[5], answer(1));
                assert_eq!(input[6]["content"], msg);
                assert_eq!(input[7]["type"], "compaction_trigger");
                req.reply.send(completed(json!([compact])))?;
                let next = requests.recv().await.unwrap();
                assert_eq!(next.body["reasoning"]["effort"], "low");
                assert_eq!(
                    next.body["input"],
                    json!([input[0], user(0), user(1), compact, update, user(2)])
                );
                next.reply.send(response(turn, 300))?;
            }
            _ => {
                assert_eq!(
                    req.body["input"],
                    json!([
                        input[0],
                        user(0),
                        user(1),
                        compact,
                        user(2),
                        answer(2),
                        user(turn)
                    ])
                );
                req.reply.send(completed(json!([answer(turn)])))?;
            }
        }
        until(h.subscribe(), || !h.get(&id).unwrap().is_turn_active()).await;
    }
    server.abort();
    Ok(())
}

#[tokio::test]
async fn filing_persists_retries_and_only_accepted_messages_restore() {
    for kind in [FilingKind::Settled, FilingKind::Deferred] {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path().into()).unwrap();
        let h = Harness::new(store.clone(), vec![]).unwrap();
        let mut session = Session::new(dir.path().into(), &Settings::default());
        session.updated = 77;
        session.set_draft("Unsent draft λ".into());
        let c = h.insert(session);
        c.save().unwrap();
        let revision = h.catalog_revision();
        assert_eq!(
            h.file_session(&c.id, FilingAction::File(kind)).unwrap(),
            FilingOutcome::Applied
        );
        let filed = c.snapshot().filing.unwrap();
        assert_eq!(filed.kind, kind);
        assert!(h.catalog_revision() > revision);
        assert_eq!(store.load().unwrap().1[0].filing, Some(filed));
        assert_eq!(store.load_session(&c.id).unwrap().updated, 77);
        h.edit(&c.id, |s| s.filing = Some(Filing { kind, at: 123 }))
            .unwrap();
        assert_eq!(
            h.file_session(&c.id, FilingAction::File(kind)).unwrap(),
            FilingOutcome::Applied
        );
        h.evict_inactive().unwrap();
        let c = h.load(&c.id).unwrap();
        assert_eq!(c.snapshot().filing, Some(Filing { kind, at: 123 }));
        assert_eq!(c.snapshot().draft.text, "Unsent draft λ");

        assert_eq!(
            h.file_session(&c.id, FilingAction::Undo).unwrap(),
            FilingOutcome::Applied
        );
        assert_eq!(store.load().unwrap().1[0].filing, None);
        assert_eq!(c.snapshot().updated, 77);
        assert_eq!(
            h.file_session(&c.id, FilingAction::File(kind)).unwrap(),
            FilingOutcome::Applied
        );
        assert!(c.snapshot().filing.unwrap().at >= filed.at);

        assert!(
            h.send(&c.id, "empty", "".into(), Settings::default())
                .is_err()
        );
        assert!(c.snapshot().filing.is_some());
        h.send(&c.id, "retry", "Continue".into(), Settings::default())
            .unwrap();
        assert!(c.snapshot().filing.is_none());
        assert!(store.load_session(&c.id).unwrap().filing.is_none());
        let mut changes = h.subscribe();
        while c.is_executing() {
            changes.changed().await.unwrap();
        }
    }
}

fn start_lingering_command(c: &Conversation) {
    let gate = c.code.shell().cwd().join(format!("hold-{}", c.id));
    crate::test_support::fifo(&gate);
    crate::test_support::start_yielded_command(
        &c.code,
        &format!("cat hold-{} >/dev/null", c.id),
        false,
    );
    c.code
        .shell()
        .runtime()
        .block_on(c.code.settle_stopped_calls());
}

#[test]
fn running_command_keeps_its_explicit_worktree_busy_until_exit() {
    let dir = tempfile::tempdir().unwrap();
    let h = Harness::new(Store::open(dir.path().join("state")).unwrap(), vec![]).unwrap();
    let main = dir.path().join("main");
    let linked = dir.path().join("linked");
    std::fs::create_dir(&main).unwrap();
    std::fs::create_dir(&linked).unwrap();
    crate::test_support::fifo(&linked.join("hold"));
    let c = h.insert(Session::new(main.clone(), &Settings::default()));
    let shell = c.code.shell();
    shell
        .exec(
            serde_json::from_value(json!({
                "cmd":"cat hold", "workdir":"../linked", "login":false, "yield_time_ms":0
            }))
            .unwrap(),
            &CancellationToken::new(),
        )
        .unwrap();
    assert!(c.is_executing_in(&main));
    assert!(c.is_executing_in(&linked));
    assert!(!c.is_executing_in(&dir.path().join("other")));
    h.stop(&c.id);
    shell.runtime().block_on(shell.settled());
    assert!(!c.is_executing_in(&linked));
}

#[test]
fn filing_confirms_only_lingering_commands_in_the_clicked_session() {
    for kind in [FilingKind::Settled, FilingKind::Deferred] {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path().into()).unwrap();
        let h = Harness::new(store.clone(), vec![]).unwrap();
        let start_session = || {
            let c = h.insert(Session::new(dir.path().into(), &Settings::default()));
            start_lingering_command(&c);
            c
        };
        let clicked = start_session();
        let other = start_session();
        let mut child = Session::new(dir.path().into(), &Settings::default());
        child.child = Some(subagents::Child {
            parent_id: clicked.id.clone(),
            profile: subagents::Profile::Explore,
        });
        let child = h.insert(child);
        assert!(
            h.file_session(&child.id, FilingAction::File(kind)).is_err(),
            "child sessions cannot be filed directly"
        );
        assert_eq!(
            h.file_session(&clicked.id, FilingAction::File(kind))
                .unwrap(),
            FilingOutcome::RunningCommands(kind)
        );
        assert!(clicked.snapshot().filing.is_none());
        assert!(clicked.code.shell().has_running_commands());

        for flag in 0..3 {
            h.edit(&clicked.id, |s| {
                s.unchecked_completion = flag == 0;
                s.needs_attention = flag == 1;
                s.interrupted = flag == 2;
            })
            .unwrap();
            assert!(
                h.file_session(&clicked.id, FilingAction::StopCommandsAndFile(kind))
                    .is_err(),
                "blocked state {flag}"
            );
            assert!(clicked.snapshot().filing.is_none());
            assert!(clicked.code.shell().has_running_commands());
        }
        h.edit(&clicked.id, |s| {
            s.unchecked_completion = false;
            s.needs_attention = false;
            s.interrupted = false;
        })
        .unwrap();
        assert_eq!(
            h.file_session(&clicked.id, FilingAction::StopCommandsAndFile(kind))
                .unwrap(),
            FilingOutcome::Applied
        );
        assert_eq!(
            store
                .load_session(&clicked.id)
                .unwrap()
                .filing
                .unwrap()
                .kind,
            kind
        );
        assert!(!clicked.code.shell().has_running_commands());
        assert!(other.code.shell().has_running_commands());
        assert!(other.snapshot().filing.is_none());
    }
}

#[test]
fn command_status_tracks_yielded_processes_without_polling() {
    use crate::shell::CommandStatus;
    for (tty, exit, stop) in [(false, 0, false), (true, 7, false), (false, 0, true)] {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path().into()).unwrap();
        let h = Harness::new(store.clone(), vec![]).unwrap();
        let c = h.insert(Session::new(dir.path().into(), &Settings::default()));
        crate::test_support::fifo(&dir.path().join("release"));
        crate::test_support::start_yielded_command(
            &c.code,
            &format!("cat release >/dev/null; printf finished; exit {exit}"),
            tty,
        );
        let snapshot = c.snapshot();
        let entry = snapshot
            .entries
            .iter()
            .find(|e| matches!(&e.kind, EntryKind::Tool { name, .. } if name == "exec_command"))
            .unwrap();
        let entry_id = entry.id.clone();
        let EntryKind::Tool {
            complete,
            failed,
            output,
            command_status,
            ..
        } = &entry.kind
        else {
            unreachable!()
        };
        assert!(
            *complete && !failed,
            "invocation returned successfully while the process lives"
        );
        assert_eq!(*command_status, Some(CommandStatus::Running));
        let original_output = output.clone();
        h.evict_inactive().unwrap();
        assert!(
            c.snapshot().entries.by_id(&entry_id).is_some(),
            "live commands must stay observable across session switches"
        );
        if stop {
            c.cancel();
        } else {
            std::fs::write(dir.path().join("release"), "").unwrap();
        }
        let expected = if stop || exit != 0 {
            CommandStatus::Failed
        } else {
            CommandStatus::Succeeded
        };
        c.code
            .shell()
            .runtime()
            .block_on(crate::test_support::poll_until(|| {
                let saved = store.load_session(&c.id).unwrap();
                matches!(&saved.entries.by_id(&entry_id).unwrap().kind,
                EntryKind::Tool { command_status: Some(status), .. } if *status == expected)
            }));
        assert!(
            matches!(&c.snapshot().entries.by_id(&entry_id).unwrap().kind,
            EntryKind::Tool { complete: true, failed: false, output, .. } if output == &original_output),
            "exit status must not rewrite the original tool result"
        );
    }
}

#[test]
fn restart_marks_only_live_command_tracking_interrupted() {
    use crate::shell::CommandStatus;
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path().into()).unwrap();
    let mut session = Session::new(dir.path().into(), &Settings::default());
    for (id, status) in [
        ("running", CommandStatus::Running),
        ("success", CommandStatus::Succeeded),
        ("failed", CommandStatus::Failed),
    ] {
        session.entries.push(Entry {
            id: id.into(),
            text: String::new(),
            kind: EntryKind::Tool {
                name: "exec_command".into(),
                input: "{}".into(),
                output: "original result".into(),
                complete: true,
                failed: false,
                command_status: Some(status),
                cell_id: None,
                parent: Some("outer".into()),
                media: vec![],
                web: None,
            },
        });
    }
    let metadata = crate::web_search::Metadata {
        searched_at: 123,
        sources: vec![],
        details: "UI-only metadata".into(),
    };
    for (id, name, output, complete, web) in [
        (
            "web-finished",
            "web__run",
            "completed text",
            true,
            Some(metadata.clone()),
        ),
        ("web-abandoned", "web__run", "", false, None),
        (
            "sound-abandoned",
            "sound__generate_audio",
            "audiogen_fixture",
            false,
            None,
        ),
    ] {
        session.entries.push(Entry {
            id: id.into(),
            text: String::new(),
            kind: EntryKind::Tool {
                name: name.into(),
                input: "{}".into(),
                output: output.into(),
                complete,
                failed: false,
                command_status: None,
                cell_id: None,
                parent: Some("outer".into()),
                media: vec![],
                web,
            },
        });
    }
    session.interrupted = true;
    store.save_session(&session).unwrap();
    let h = Harness::new(store.clone(), store.load().unwrap().1).unwrap();
    let conversation = h.load(&session.id).unwrap();
    assert!(!conversation.is_executing());
    let saved = store.load_session(&session.id).unwrap();
    for (id, expected) in [
        ("running", CommandStatus::Interrupted),
        ("success", CommandStatus::Succeeded),
        ("failed", CommandStatus::Failed),
    ] {
        assert!(matches!(&saved.entries.by_id(id).unwrap().kind,
            EntryKind::Tool { command_status: Some(status), output, .. } if *status == expected && output == "original result"));
    }
    assert!(matches!(
        &saved.entries.by_id("web-finished").unwrap().kind,
        EntryKind::Tool { output, web: Some(actual), complete: true, failed: false, .. }
            if output == "completed text" && actual == &metadata
    ));
    assert!(matches!(
        &saved.entries.by_id("web-abandoned").unwrap().kind,
        EntryKind::Tool { output, complete: true, failed: true, .. } if !output.is_empty()
    ));
    assert!(matches!(
        &saved.entries.by_id("sound-abandoned").unwrap().kind,
        EntryKind::Tool { output, complete: true, failed: true, .. } if output.contains("audiogen_fixture")
    ));
    assert!(!saved.interrupted);
    assert_eq!(
        saved
            .entries
            .iter()
            .filter(|e| matches!(e.kind, EntryKind::Notice))
            .count(),
        1,
        "the interrupted turn, tool and command share one restart notice"
    );
    assert!(saved.needs_attention);
    assert!(
        !serde_json::to_string(&plaintext_context(&saved))
            .unwrap()
            .contains("UI-only metadata")
    );
}

#[tokio::test]
async fn async_questionnaire_answers_steer_and_resume_without_replaying_the_tool() -> Result<()> {
    use crate::test_support::{completed, streaming_server, until};

    let dir = tempfile::tempdir()?;
    let store = crate::test_support::authenticated_store(dir.path().into());
    let settings = Settings::default();
    let (url, mut requests, server) = streaming_server().await;
    let open = || {
        Harness::with_provider(
            store.clone(),
            store.load()?.1,
            Provider::fixture(store.clone(), url.clone()),
        )
    };
    let h = open()?;
    let mut session = Session::new(dir.path().into(), &settings);
    session.rename("Async questionnaire fixture".into());
    let c = h.insert(session);
    let id = c.id.clone();
    h.send(&id, "initial", "Draft a report".into(), settings.clone())?;
    let first = requests.recv().await.unwrap();
    let source = r#"for (const questions of [
        [{id:"audience",question:"Audience?",kind:"text"}, {id:"locale",question:"Which language?",kind:"text"}],
        [{id:"length",question:"Length?",kind:"text"}]
    ]) text(await tools.ask_user_async({questions}));"#;
    first.reply.send(completed(
        json!([{"type":"custom_tool_call","name":"exec","call_id":"ask","input":source}]),
    ))?;
    let working = requests.recv().await.unwrap();
    let out = working.body["input"]
        .as_array()
        .unwrap()
        .iter()
        .find(|v| v["call_id"] == "ask" && v.get("output").is_some())
        .unwrap();
    assert_eq!(
        out["output"]
            .as_str()
            .unwrap()
            .matches(r#"{"accepted":true}"#)
            .count(),
        2
    );
    let pending = store.load_session(&id)?.async_questions;
    let [early, late] = &pending[..] else {
        panic!("both questions should be durable")
    };
    for q in &pending {
        assert!(
            matches!(&c.snapshot().entries.by_id(&q.id).unwrap().kind, EntryKind::Tool {complete:true, failed:false, output, ..} if output == r#"{"accepted":true}"#)
        );
    }

    h.edit(&id, |s| s.set_draft("Unrelated composer draft".into()))?;
    std::fs::write(dir.path().join("private-notes"), "not an attachment")?;
    let answer = "  Engineers\n@private-notes worldwide\n\n[locale] Answer  ";
    let image = |color| -> Result<_> {
        let mut png = std::io::Cursor::new(Vec::new());
        image::RgbaImage::from_pixel(3, 2, image::Rgba(color))
            .write_to(&mut png, image::ImageFormat::Png)?;
        crate::media::MediaStore::new(store.root().join("attachments")).image(png.get_ref())
    };
    let first_image = image([0, 128, 64, 255])?;
    let second_image = image([255, 0, 0, 255])?;
    let reply = || {
        h.answer_question(
            &id,
            &early.id,
            vec![
                crate::questionnaire::Answer {
                    text: answer.into(),
                    attachments: vec![crate::chat_attachment::ChatAttachment::Image(
                        first_image.clone(),
                    )],
                },
                crate::questionnaire::Answer {
                    text: "français".into(),
                    attachments: vec![crate::chat_attachment::ChatAttachment::Image(
                        second_image.clone(),
                    )],
                },
            ],
            settings.clone(),
        )
    };
    reply()?;
    assert!(reply().is_err(), "do not accept a stale submission");
    let report = crate::test_support::activity(&store);
    assert_eq!(report.totals.prompts, 2);
    assert_eq!(report.totals.answers, 1);
    assert_eq!(report.totals.attachments, 2);
    assert_eq!(
        report.totals.characters,
        ("Draft a report".chars().count() + answer.chars().count() + "français".chars().count())
            as u64
    );
    assert_eq!(report.performance.tools["ask_user_async"].calls, 2);
    let state = store.load_session(&id)?;
    assert_eq!(state.draft.text, "Unrelated composer draft");
    assert_eq!(state.pending_submissions.len(), 1);
    let entry = state.entries.by_id(&state.pending_submissions[0]).unwrap();
    assert!(
        entry.text.contains("Audience?")
            && entry.text.contains(answer)
            && entry.text.contains("Which language?")
            && entry.text.contains("français")
    );
    let rebuilt = plaintext_context(&state);
    let parts = rebuilt.last().unwrap()["content"].as_array().unwrap();
    let first_img_pos = parts
        .iter()
        .position(|p| p["media"]["path"] == json!(first_image.path))
        .expect("first image preserved in rebuilt context");
    let locale_pos = parts
        .iter()
        .position(|p| p["text"].as_str().is_some_and(|t| t.contains("français")))
        .expect("second answer text preserved in rebuilt context");
    let second_img_pos = parts
        .iter()
        .position(|p| p["media"]["path"] == json!(second_image.path))
        .expect("second image preserved in rebuilt context");
    assert!(first_img_pos < locale_pos && locale_pos < second_img_pos);
    let rebuilt_text: String = parts.iter().filter_map(|p| p["text"].as_str()).collect();
    assert!(rebuilt_text.contains(&early.id) && rebuilt_text.contains(answer));
    assert!(!rebuilt_text.contains("not an attachment"));
    let mut completion: Value = serde_json::from_str(&completed(json!([])))?;
    completion["response"]["usage"]["input_tokens"] =
        json!(settings.context_limit(&settings.model));
    completion["response"]["usage"]["output_tokens_details"]["reasoning_tokens"] = json!(7);
    working.reply.send(completion.to_string())?;
    let native = requests.recv().await.unwrap();
    assert_eq!(
        native.body["input"].as_array().unwrap().last().unwrap()["type"],
        "compaction_trigger"
    );
    native.reply.send(completed(
        json!([{"type":"compaction","encrypted_content":"opaque"}]),
    ))?;
    let steered = requests.recv().await.unwrap();
    assert_eq!(
        crate::test_support::activity(&store)
            .totals
            .tokens
            .reasoning,
        Some(7)
    );
    let inputs = steered.body["input"].as_array().unwrap();
    let answers: Vec<_> = inputs
        .iter()
        .filter(|v| {
            v["role"] == "user"
                && v["content"].as_array().is_some_and(|arr| {
                    arr.iter()
                        .any(|p| p["text"].as_str().is_some_and(|t| t.contains(&early.id)))
                })
        })
        .collect();
    assert_eq!(answers.len(), 1);
    let wire = answers[0]["content"].as_array().unwrap();
    let wire_text: String = wire.iter().filter_map(|p| p["text"].as_str()).collect();
    assert!(wire_text.contains(answer) && wire_text.contains("français"));
    let wire_images: Vec<_> = wire
        .iter()
        .filter(|p| p["type"] == "input_image")
        .map(|p| p["image_url"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(
        wire_images,
        [
            crate::media::data_url(first_image.prepared.as_ref().unwrap(), "image/png")?,
            crate::media::data_url(second_image.prepared.as_ref().unwrap(), "image/png")?,
        ]
    );
    steered.reply.send(completed(json!([])))?;
    until(h.subscribe(), || !c.is_executing()).await;
    assert_eq!(c.status(), ConversationStatus::Completed);

    assert!(
        h.file_session(&id, FilingAction::File(FilingKind::Settled))
            .is_err(),
        "an otherwise idle session still has an unanswered questionnaire"
    );

    h.send(&id, "next", "Check sources".into(), settings.clone())?;
    let front = h.take_notifications().pop().expect("outstanding question");
    assert_eq!(front.kind, notifications::Kind::Question(late.id.clone()));
    let _stopped_request = requests.recv().await.unwrap();
    h.stop(&id);
    until(h.subscribe(), || !c.is_executing()).await;
    assert!(h.notification_is_current(&front));
    drop(c);
    drop(h);
    let h = open()?;
    assert!(h.summaries()[0].has_async_question);
    let c = h.load(&id)?;
    assert!(!c.is_executing());
    assert!(h.take_notifications().is_empty());
    assert_eq!(
        c.snapshot().async_questions.as_slice(),
        std::slice::from_ref(late)
    );
    h.edit(&id, |s| s.usage.input = settings.context_limit(&s.model))?;
    let prior = c.snapshot().input.len();
    h.answer_question(&id, &late.id, vec!["Two pages".into()], settings.clone())?;
    let compact = requests.recv().await.unwrap();
    assert_eq!(
        compact.body["input"].as_array().unwrap().last().unwrap()["type"],
        "compaction_trigger"
    );
    let reset = c
        .snapshot()
        .input
        .range(prior)
        .find(|item| item["role"] == "developer")
        .unwrap()
        .clone();
    compact.reply.send(completed(
        json!([{"type":"compaction","encrypted_content":"resumed"}]),
    ))?;
    let resumed = requests.recv().await.unwrap();
    let input = resumed.body["input"].as_array().unwrap();
    assert!(input.contains(&reset));
    let message = input.last().unwrap();
    assert_eq!(message["role"], "user");
    let text = message["content"].as_str().unwrap();
    assert!(text.contains(&late.id) && text.contains("Length?") && text.contains("Two pages"));
    resumed.reply.send(completed(json!([])))?;
    until(h.subscribe(), || !c.is_executing()).await;
    assert!(store.load_session(&id)?.async_questions.is_empty());
    h.evict_inactive()?;
    h.send(&id, "follow-up", "Continue".into(), settings)?;
    let next = requests.recv().await.unwrap();
    assert_eq!(
        next.body["input"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|item| **item == reset)
            .count(),
        1
    );
    next.reply.send(completed(json!([])))?;
    until(h.subscribe(), || !h.get(&id).unwrap().is_executing()).await;
    server.abort();
    Ok(())
}

#[tokio::test]
async fn file_submissions_are_durable_idempotent_and_keep_failed_drafts() {
    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().join("project");
    std::fs::create_dir(&project).unwrap();
    let store = Store::open(dir.path().join("state")).unwrap();
    let mut session = Session::new(project.clone(), &Settings::default());
    let text = "@@ -1 +1 @@\nRead @missing @\"bad\\q\" and @source.rs";
    session.set_draft(text.into());
    std::fs::write(project.join("source.rs"), "captured λ").unwrap();
    let id = session.id.clone();
    store.save_session(&session).unwrap();
    let h = Harness::new(store.clone(), store.load().unwrap().1).unwrap();
    h.send(&id, "files", text.into(), Settings::default())
        .unwrap();
    let c = h.get(&id).unwrap();
    crate::test_support::until(h.subscribe(), || !c.is_running()).await;
    let state = c.snapshot();
    let EntryKind::User {
        tagged_files: files,
        ..
    } = &state.entries.by_id("files").unwrap().kind
    else {
        panic!("expected user submission")
    };
    assert_eq!(files.len(), 1);
    assert_eq!(files[0].inline.as_deref(), Some("captured λ"));
    std::fs::remove_file(project.join("source.rs")).unwrap();
    h.edit(&id, |s| s.consume_pending()).unwrap();
    h.send(&id, "files", text.into(), Settings::default())
        .unwrap();
    let saved = store.load_session(&id).unwrap();
    assert_eq!(saved.entries.iter().filter(|e| e.id == "files").count(), 1);
    assert_eq!(saved.entries.by_id("files").unwrap().text, text);
    let mut replay = serde_json::json!(plaintext_context(&saved));
    crate::media::project(&mut replay, false).unwrap();
    assert!(replay.to_string().contains("captured λ"));
    crate::test_support::until(h.subscribe(), || !c.is_turn_active()).await;
    let fork = h.fork(&id, "files", &Settings::default()).unwrap();
    h.remove(&id).unwrap();
    let snapshot_path = &files[0].snapshot;
    assert_eq!(
        std::fs::read_to_string(snapshot_path).unwrap(),
        "captured λ"
    );
    h.remove(&fork).unwrap();
    assert!(
        !snapshot_path.exists(),
        "last fork releases the durable capture"
    );
    let mut fresh = Session::new(project.clone(), &Settings::default());
    fresh.title = "Fixture".into();
    std::fs::write(project.join("fresh"), "first version").unwrap();
    h.send_new(fresh.clone(), "first", "@fresh".into(), Settings::default())
        .unwrap();
    let new = h.get(&fresh.id).unwrap();
    crate::test_support::until(h.subscribe(), || !new.is_running()).await;
    h.edit(&fresh.id, |s| s.consume_pending()).unwrap();
    std::fs::remove_file(project.join("fresh")).unwrap();
    h.send_new(fresh.clone(), "first", "@fresh".into(), Settings::default())
        .unwrap();
    assert_eq!(
        store
            .load_session(&fresh.id)
            .unwrap()
            .entries
            .iter()
            .filter(|e| e.id == "first")
            .count(),
        1
    );
}
#[test]
fn evicting_transcript_keeps_completed_cell_results_and_shared_store() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path().into()).unwrap();
    let h = Harness::new(store.clone(), vec![]).unwrap();
    let mut session = Session::new(dir.path().into(), &Settings::default());
    let id = session.id.clone();
    session.entries.push(Entry::new(
        EntryKind::User {
            questionnaire: None,
            skill_links: vec![],
            skills: vec![],
            tagged_files: vec![],
            attachments: vec![],
            sent_at: 1_750_000_123,
            steering: false,
        },
        "preserved history",
    ));
    let c = h.insert(session);
    let cell = c
        .code
        .exec_output(
            "store('key','retained'); await yield_control(); while (!load('release')) await new Promise(r => setTimeout(r, 1));text('unread result');",
            "parent",
            &CancellationToken::new(),
        )
        .unwrap()
        .cell_id
        .unwrap();
    c.code
        .exec(
            "store('release',true);",
            "release",
            &CancellationToken::new(),
        )
        .unwrap();
    c.code
        .shell()
        .runtime()
        .block_on(c.code.settle_stopped_calls());
    c.code.shell().runtime().block_on(c.code.shell().settled());
    h.evict_inactive().unwrap();
    assert!(c.snapshot().entries.is_empty());
    let loaded = h.load(&id).unwrap();
    assert_eq!(loaded.snapshot().entries[0].text, "preserved history");
    assert!(
        loaded
            .code
            .wait(
                &json!({"cell_id":cell}).to_string(),
                &CancellationToken::new()
            )
            .unwrap()
            .contains("unread result")
    );
    assert!(
        loaded
            .code
            .exec("text(load('key'));", "next", &CancellationToken::new())
            .unwrap()
            .contains("retained")
    );
}
#[test]
fn image_snapshots_persist_and_cleanup_failure_never_resurrects_deleted_sessions() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path().join("state")).unwrap();
    let session = Session::new(dir.path().into(), &Settings::default());
    let id = session.id.clone();
    store.save_session(&session).unwrap();
    let h = Harness::new(store.clone(), vec![]).unwrap();
    let c = h.insert(session);
    let source = dir.path().join("image.png");
    std::fs::write(&source, crate::media::tests::png()).unwrap();
    let result = c
        .code
        .exec_output(
            "image(await tools.view_image({path:'image.png'}));",
            "view",
            &CancellationToken::new(),
        )
        .unwrap();
    let media = result.media().remove(0);
    let saved = store.load_session(&id).unwrap();
    assert!(saved.entries.iter().any(
        |e| matches!(&e.kind,EntryKind::Tool {media:m,complete:true,..} if m==&vec![media.clone()])
    ));
    std::fs::remove_file(&source).unwrap();
    assert_eq!(
        std::fs::read(&media.path).unwrap(),
        crate::media::tests::png()
    );
    h.remove(&id).unwrap();
    assert!(h.get(&id).is_none());
    assert!(!media.path.exists());
    c.save().unwrap();
    assert!(store.load_session(&id).is_err());
    assert!(store.load().unwrap().1.is_empty());
    std::fs::write(&source, crate::media::tests::png()).unwrap();
    let late = c
        .code
        .exec_output(
            "image(await tools.view_image({path:'image.png'}));",
            "late",
            &CancellationToken::new(),
        )
        .unwrap();
    assert!(late.failed);
    assert!(store.load().unwrap().1.is_empty());
}
#[test]
fn missing_login_preserves_a_message_across_retry_and_restart() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path().into()).unwrap();
    let session = Session::new(dir.path().into(), &Settings::default());
    let id = session.id.clone();
    let harness = Harness::new(store.clone(), vec![]).unwrap();
    harness.insert(session);
    harness
        .send(
            &id,
            "preserved-submission",
            "Do not lose this request".into(),
            Settings::default(),
        )
        .unwrap();
    for attempt in 0..2 {
        harness
            .runtime
            .as_ref()
            .unwrap()
            .block_on(crate::test_support::until(harness.subscribe(), || {
                !harness.get(&id).unwrap().is_turn_active()
            }));
        let snapshot = harness.get(&id).unwrap().snapshot();
        assert_eq!(
            snapshot
                .entries
                .by_id(&snapshot.pending_submissions[0])
                .unwrap()
                .text,
            "Do not lose this request"
        );
        assert_eq!(
            snapshot
                .entries
                .iter()
                .filter(|e| matches!(e.kind, EntryKind::User { .. }))
                .count(),
            1
        );
        assert!(snapshot.needs_attention);
        assert_eq!(
            snapshot
                .entries
                .iter()
                .filter(|e| matches!(e.kind, EntryKind::Notice))
                .count(),
            attempt + 1
        );
        if attempt == 0 {
            harness.start(&id, Settings::default()).unwrap();
        }
    }
    let (_, sessions, _) = store.load().unwrap();
    let restored = store.load_session(&sessions[0].id).unwrap();
    assert_eq!(restored.pending_submissions, ["preserved-submission"]);
    assert_eq!(
        restored.entries.by_id("preserved-submission").unwrap().text,
        "Do not lose this request"
    );
}
#[test]
fn repair_does_not_repeat_successful_calls_and_closes_orphans() {
    let mut s = Session::new(std::env::temp_dir(), &Settings::default());
    s.input = vec![
        json!({"type":"custom_tool_call","call_id":"done"}),
        json!({"type":"custom_tool_call_output","call_id":"done","output":"ok"}),
        json!({"type":"function_call","call_id":"interrupted"}),
    ]
    .into();
    s.entries.push(Entry {
        id: "interrupted".into(),
        text: String::new(),
        kind: EntryKind::Tool {
            name: "exec".into(),
            input: "text(1)".into(),
            output: String::new(),
            complete: false,
            command_status: None,
            failed: false,
            cell_id: None,
            parent: None,
            media: vec![],
            web: None,
        },
    });
    repair_calls(&mut s);
    assert_eq!(s.input.len(), 4);
    assert_eq!(s.input[3]["call_id"], "interrupted");
    assert_eq!(s.input[3]["type"], "function_call_output");
    assert_eq!(s.input[3]["output"], INTERRUPTED_CALL);
    assert_eq!(s.input[1]["output"], "ok");
    assert!(matches!(
        s.entries.by_id("interrupted").unwrap().kind,
        EntryKind::Tool {
            complete: true,
            failed: true,
            ..
        }
    ));
    repair_calls(&mut s);
    assert_eq!(s.input.len(), 4);
}
