use super::*;
use crate::{
    auth::Credentials,
    store::{Session, Settings, Store},
    test_support::server,
};
use std::sync::Mutex;
use tokio::io::AsyncWriteExt;

fn fixture() -> (tempfile::TempDir, Store, WebSearch, Arc<Mutex<String>>) {
    let dir = tempfile::tempdir().unwrap();
    let store = crate::test_support::authenticated_store(dir.path().into());
    let model = Arc::new(Mutex::new("fixture-selected-model".to_owned()));
    let selected = model.clone();
    let web = WebSearch::new(
        Auth::new(store.clone()).unwrap(),
        "fixture-session".into(),
        Arc::new(move || Ok(selected.lock().unwrap().clone())),
        WebSearch::client().unwrap(),
    );
    (dir, store, web, model)
}
#[test]
fn commands_match_all_ten_operations_and_reject_invalid_arguments() {
    let args = json!({
        "search_query":[{"q":"compiler","recency":7,"domains":["rust-lang.org"]}],
        "image_query":[{"q":"waterfall"}],
        "open":[{"ref_id":"https://example.org/manual.pdf","lineno":37}],
        "click":[{"ref_id":"turn0view3","id":17}],
        "find":[{"ref_id":"turn2view1","pattern":"λ section"}],
        "screenshot":[{"ref_id":"turn1view0","pageno":0}],
        "finance":[{"ticker":"BTC","type":"crypto","market":""}],
        "weather":[{"location":"Finland, Uusimaa, Helsinki","start":"2026-11-15","duration":3}],
        "sports":[{"fn":"schedule","league":"nba","team":"LAL","opponent":"BOS","date_from":"2026-11-14","date_to":"2026-11-20","num_games":2,"locale":"en-US"}],
        "time":[{"utc_offset":"-03:30"}],
        "response_length":"long"
    });
    let parsed = commands::SearchCommands::parse(&args.to_string()).unwrap();
    let mut expected = args;
    expected["sports"][0]["tool"] = json!("sports");
    assert_eq!(serde_json::to_value(parsed).unwrap(), expected);
    for invalid in [
        json!({}),
        json!({"open":[]}),
        json!({"open":[{"ref_id":" "}]}),
        json!({"search_query":[{"q":"hello","domains":["https://example.org"]}]}),
        json!({"screenshot":[{"ref_id":"x","pageno":-1}]}),
        json!({"sports":[{"fn":"rankings","league":"nba"}]}),
        json!({"search_query":[{"q":"hi","typo":true}]}),
        json!({"time":[{"utc_offset":"+00:00"}],"literature_search_query":[{"q":"papers"}]}),
        json!({"search_query":[{"q":"a"},{"q":"b"},{"q":"c"},{"q":"d"}]}),
        json!({"search_query":[{"q":"a"},{"q":"b"},{"q":"c"},{"q":"d"},{"q":"e"}],"response_length":"long"}),
    ] {
        assert!(
            commands::SearchCommands::parse(&invalid.to_string()).is_err(),
            "{invalid}"
        );
    }
    assert!(commands::SearchCommands::parse(r#"{"search_query":[{"q":"a"},{"q":"b"},{"q":"c"},{"q":"d"}],"response_length":"medium"}"#).is_ok());
}

#[tokio::test]
async fn transport_preserves_metadata_and_snapshots_model_without_conversation_context() {
    let (_dir, _, mut web, model) = fixture();
    let result = json!({"type":"text_result","ref_id":"turn0search0","title":"Manual","url":"https://example.org/manual","future_field":{"private_ui":"metadata-only"}});
    let reply = json!({"output":"Read https://example.org/manual (turn0search0)","encrypted_output":"not-agent-output","results":[result.clone()]}).to_string();
    let (url, mut requests, server) = server(vec![
        (200, reply),
        (200, json!({"output":"follow-up"}).to_string()),
    ])
    .await;
    web.endpoint = format!("{url}/alpha/search");
    let response = web
        .call(
            r#"{"search_query":[{"q":"manual","domains":["example.org"],"recency":14}]}"#,
            &CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(
        response.text,
        "Read https://example.org/manual (turn0search0)"
    );
    assert_eq!(
        serde_json::from_str::<Value>(&response.metadata.details).unwrap(),
        json!([result])
    );
    assert_eq!(
        response.metadata.sources,
        vec![Source {
            title: "Manual".into(),
            url: "https://example.org/manual".into()
        }]
    );
    let first = requests.recv().await.unwrap();
    assert!(first.starts_with("POST /alpha/search "));
    for (name, value) in [
        ("authorization", "Bearer fixture-access"),
        ("chatgpt-account-id", "fixture-account"),
    ] {
        assert_eq!(
            crate::test_support::header(&first, name),
            Some(value),
            "{name}"
        );
    }
    let first: Value = serde_json::from_str(first.split_once("\r\n\r\n").unwrap().1).unwrap();
    assert_eq!(first["id"], "fixture-session");
    assert_eq!(first["model"], *model.lock().unwrap());
    assert_eq!(
        first["commands"],
        json!({"search_query":[{"q":"manual","domains":["example.org"],"recency":14}]})
    );
    assert_eq!(
        first["settings"],
        json!({"external_web_access":true,"allowed_callers":["direct"]})
    );
    assert!(first["max_output_tokens"].as_u64().unwrap() > 0);
    assert!(first.get("input").is_none());
    *model.lock().unwrap() = "fixture-second-model".into();
    let second = web
        .call(
            r#"{"open":[{"ref_id":"turn0search0"}]}"#,
            &CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(second.metadata.details, "[]");
    let request = requests.recv().await.unwrap();
    let request: Value = serde_json::from_str(request.split_once("\r\n\r\n").unwrap().1).unwrap();
    assert_eq!(request["id"], first["id"]);
    assert_eq!(request["model"], "fixture-second-model");
    assert_eq!(request["settings"]["external_web_access"], true);
    assert_eq!(request["commands"]["open"][0]["ref_id"], "turn0search0");
    assert!(request.get("input").is_none());
    server.await.unwrap();
}

#[tokio::test]
async fn http_and_malformed_failures_preserve_details_without_replay() {
    let (_dir, _, mut web, _) = fixture();
    let large_error = "service λ\n".repeat(1000);
    let (url, _requests, server) = server(vec![
        (429, format!("{large_error} fixture-access fixture-refresh")),
        (200, "{broken".into()),
        (
            200,
            json!({"output": 123, "results": [{"private_ui": "metadata-only-marker"}]}).to_string(),
        ),
    ])
    .await;
    web.endpoint = url;
    let args = r#"{"time":[{"utc_offset":"+00:00"}]}"#;
    let error = web
        .call(args, &CancellationToken::new())
        .await
        .err()
        .unwrap();
    assert!(error.to_string().contains("429"));
    assert!(!error.to_string().contains("service λ"));
    let failure = error.downcast_ref::<Failure>().unwrap();
    let diagnostic: Value = serde_json::from_str(&failure.metadata.details).unwrap();
    assert_eq!(
        diagnostic["response_body"],
        format!("{large_error} [redacted] [redacted]")
    );
    assert!(!failure.metadata.details.contains("fixture-access"));
    assert!(!failure.metadata.details.contains("fixture-refresh"));

    assert!(web.call(args, &CancellationToken::new()).await.is_err());

    let malformed = web
        .call(args, &CancellationToken::new())
        .await
        .err()
        .unwrap();
    assert!(!format!("{malformed:#}").contains("metadata-only-marker"));
    let failure = malformed.downcast_ref::<Failure>().unwrap();
    assert!(failure.metadata.details.contains("metadata-only-marker"));
    server.await.unwrap();

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    web.endpoint = format!("http://{}", listener.local_addr().unwrap());
    let partial = r#"{"output":"incomplete","results":[{"private":"partial-ui-only"}]}"#;
    let truncated_server = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        crate::test_support::read_request(&mut socket).await;
        socket
            .write_all(
                format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{partial}",
                    partial.len() + 50
                )
                .as_bytes(),
            )
            .await
            .unwrap();
        socket.shutdown().await.unwrap();
    });
    let truncated = web
        .call(args, &CancellationToken::new())
        .await
        .err()
        .unwrap();
    assert!(!truncated.to_string().contains("partial-ui-only"));
    let failure = truncated.downcast_ref::<Failure>().unwrap();
    assert!(failure.metadata.details.contains("partial-ui-only"));
    truncated_server.await.unwrap();
}

#[tokio::test]
async fn cancellation_drops_an_inflight_request() {
    let (_dir, _, mut web, _) = fixture();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    web.endpoint = format!("http://{}", listener.local_addr().unwrap());
    let args = r#"{"time":[{"utc_offset":"+00:00"}]}"#;
    assert!(web.call("{}", &CancellationToken::new()).await.is_err());
    let pre_cancelled = CancellationToken::new();
    pre_cancelled.cancel();
    assert!(web.call(args, &pre_cancelled).await.is_err());
    assert!(futures_util::FutureExt::now_or_never(listener.accept()).is_none());

    let cancel = CancellationToken::new();
    let caller = web.call(args, &cancel);
    tokio::pin!(caller);
    let _socket = tokio::select! {
        _ = &mut caller => panic!("web call finished before cancellation"),
        socket = async {
            let (mut socket, _) = listener.accept().await.unwrap();
            crate::test_support::read_request(&mut socket).await;
            socket
        } => socket,
    };
    cancel.cancel();
    assert!(matches!(
        futures_util::FutureExt::now_or_never(caller),
        Some(Err(_))
    ));
}

#[test]
fn metadata_retains_unknown_fields_and_excludes_unsafe_links() {
    let results = vec![
        json!({"url":"javascript:alert(1)","title":"unsafe"}),
        json!({"url":"data:text/html,hi","title":"data"}),
        json!({"url":"https://example.org","title":"safe","new_kind":"retained λ"}),
    ];
    let metadata = Metadata::new(123, results.clone()).unwrap();
    assert_eq!(metadata.sources.len(), 1);
    assert_eq!(metadata.sources[0].title, "safe");
    assert_eq!(
        serde_json::from_str::<Value>(&metadata.details).unwrap(),
        json!(results)
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn code_mode_returns_text_only_persists_metadata() {
    use crate::{
        code_mode::{CodeMode, Event},
        shell::Shell,
        store::{Entry, EntryKind},
    };
    let (dir, store, mut web, _) = fixture();
    let (url, _requests, server) = server(vec![(
        200,
        json!({"output":"Visible result","results":[{"type":"new_kind","secret_marker":"ui-only"}]})
            .to_string(),
    )])
    .await;
    web.endpoint = url;
    let mut session = Session::new(dir.path().into(), &Settings::default());
    let session_id = session.id.clone();
    let state = Arc::new(Mutex::new(session.clone()));
    let observed = state.clone();
    let save = store.clone();
    let web = Arc::new(web);
    let code = CodeMode::new(
        Arc::new(Shell::with_runtime(
            dir.path().into(),
            tokio::runtime::Handle::current(),
        )),
        Arc::new(move |event| {
            if let Event::Tool(event) = event {
                let mut session = observed.lock().unwrap();
                if let Some(output) = event.output {
                    let entry = session.entries.by_id_mut(&event.id).unwrap();
                    if let EntryKind::Tool {
                        output: text,
                        complete,
                        web,
                        ..
                    } = &mut entry.kind
                    {
                        *text = output;
                        *complete = true;
                        *web = event.web;
                    }
                } else {
                    session.entries.push(Entry {
                        id: event.id,
                        text: String::new(),
                        kind: EntryKind::Tool {
                            name: event.name,
                            input: event.input,
                            output: String::new(),
                            complete: false,
                            failed: false,
                            command_status: None,
                            cell_id: None,
                            parent: Some(event.parent),
                            media: vec![],
                            web: None,
                        },
                    });
                }
                save.save_session(&session)?;
            }
            Ok(())
        }),
    )
    .with_web(web);
    let result = tokio::task::spawn_blocking(move || {
        code.exec_output(
            r#"const r = await tools.web__run({time:[{utc_offset:'+00:00'}]}); text(typeof r === 'string' ? r : 'not-string');"#,
            "outer",
            &CancellationToken::new(),
        )
    })
    .await
    .unwrap()
    .unwrap();
    assert!(!result.failed);
    assert!(result.summary().contains("Visible result"));
    assert!(!result.summary().contains("ui-only"));
    server.await.unwrap();
    session = store.load_session(&session_id).unwrap();
    assert_eq!(session.entries.len(), 1);
    assert!(
        matches!(&session.entries[0].kind, EntryKind::Tool { web: Some(metadata), complete: true, .. } if metadata.details.contains("ui-only"))
    );
}

#[tokio::test]
async fn definite_unauthorized_refreshes_once_and_preserves_request_identity() {
    let (_dir, store, mut web, _) = fixture();
    let (issuer, mut refreshes, refresh_server)=server(vec![(200,json!({"access_token":"rotated-access","refresh_token":"rotated-refresh","expires_in":3600}).to_string())]).await;
    web.auth = Auth::fixture(store.clone(), issuer);
    let (url, mut requests, server) = server(vec![
        (401, "expired".into()),
        (401, "still unauthorized".into()),
    ])
    .await;
    web.endpoint = url;
    let error = web
        .call(
            r#"{"time":[{"utc_offset":"+00:00"}]}"#,
            &CancellationToken::new(),
        )
        .await
        .err()
        .unwrap();
    assert!(error.to_string().contains("401"));
    let first = requests.recv().await.unwrap();
    let second = requests.recv().await.unwrap();
    assert_eq!(
        crate::test_support::header(&first, "authorization"),
        Some("Bearer fixture-access")
    );
    assert_eq!(
        crate::test_support::header(&second, "authorization"),
        Some("Bearer rotated-access")
    );
    assert_eq!(
        serde_json::from_str::<Value>(first.split_once("\r\n\r\n").unwrap().1).unwrap(),
        serde_json::from_str::<Value>(second.split_once("\r\n\r\n").unwrap().1).unwrap()
    );
    assert!(
        refreshes
            .recv()
            .await
            .unwrap()
            .contains("refresh_token=fixture-refresh")
    );
    let saved: Credentials = store.read_optional("auth.json").unwrap().unwrap();
    assert_eq!(saved.refresh_token, "rotated-refresh");
    server.await.unwrap();
    refresh_server.await.unwrap();
}
