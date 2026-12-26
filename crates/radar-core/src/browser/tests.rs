use super::*;
use std::process::Command;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

#[test]
fn address_boundary() {
    assert_eq!(
        address(" localhost:8000/path ").unwrap(),
        "http://localhost:8000/path"
    );
    assert_eq!(address("example.org").unwrap(), "https://example.org/");
    for url in ["chrome://settings", ""] {
        assert!(address(url).is_err(), "{url}");
    }
}
fn worktrees(dir: &Path) -> (PathBuf, PathBuf) {
    let main = dir.join("repo");
    let tree = main.join("nested-worktree");
    fs::create_dir(&main).unwrap();
    for args in [
        vec!["init", "-q"],
        vec![
            "-c",
            "user.name=Radar",
            "-c",
            "user.email=test@localhost",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "--allow-empty",
            "-qm",
            "init",
        ],
        vec!["worktree", "add", "-q", "--detach", tree.to_str().unwrap()],
    ] {
        assert!(
            Command::new("git")
                .current_dir(&main)
                .args(args)
                .status()
                .unwrap()
                .success()
        );
    }
    (main, tree)
}
#[test]
fn worktree_profile_uses_registered_checkout_and_relative_project() {
    let home = tempfile::tempdir().unwrap();
    let (main, tree) = worktrees(home.path());
    assert_eq!(profile_key(&tree).unwrap(), profile_key(&main).unwrap());
    for root in [&main, &tree] {
        fs::create_dir(root.join("app")).unwrap();
    }
    assert_eq!(
        profile_key(&tree.join("app")).unwrap(),
        profile_key(&main.join("app")).unwrap()
    );
    assert_ne!(
        profile_key(&main).unwrap(),
        profile_key(&main.join("app")).unwrap()
    );
    let plain = tempfile::tempdir().unwrap();
    let alias = home.path().join("alias");
    std::os::unix::fs::symlink(plain.path(), &alias).unwrap();
    let key = profile_key(plain.path()).unwrap();
    assert_ne!(key, profile_key(home.path()).unwrap());
    assert_eq!(key, profile_key(&alias).unwrap());
}
async fn fixture() -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        loop {
            let (mut socket, _) = listener.accept().await.unwrap();
            tokio::spawn(async move {
                let mut request = Vec::new();
                let mut buf = [0; 2048];
                while !request.windows(4).any(|s| s == b"\r\n\r\n") {
                    let n = socket.read(&mut buf).await.unwrap();
                    if n == 0 {
                        return;
                    }
                    request.extend(&buf[..n]);
                }
                let req = String::from_utf8_lossy(&request);
                let seed = req.starts_with("GET /seed ");
                let cookie = req.lines().any(|l| {
                    l.to_ascii_lowercase().starts_with("cookie:") && l.contains("login=radar")
                });
                let color = if seed || cookie { "#00ff00" } else { "#ff0000" };
                let body = if req.starts_with("GET /mobile ") {
                    r#"<!DOCTYPE html><style>@media(min-width:500px){#menu{display:none}}</style>
                    <h1 id="metrics"></h1><button id="menu" onclick="document.getElementById('links').hidden=false;this.remove()">Menu</button>
                    <nav id="links" hidden><label>Email<input id="email" value="FORM_VALUE_SECRET"></label>
                    <label>Quantity<input id="qty" type="number" value="12"></label>
                    <input type="password" aria-label="PIN" value="PASSWORD_SECRET">
                    <button aria-labelledby="email">Alias</button><button id="apply" disabled>Apply</button><a href="/guide">Guide</a>
                    <iframe srcdoc="<button>Frame-only action</button>"></iframe></nav>
                    <script>onresize=()=>metrics.textContent=[innerWidth,innerHeight,Math.round(devicePixelRatio*100)/100].join('/');
                    onresize(); email.oninput=()=>queueMicrotask(()=>apply.disabled=email.value!=='reader@example.org');</script>"#.into()
                } else if req.starts_with("GET /eval ") {
                    r#"<!doctype html><button id="run">Run</button><script>
                    let runs=0; run.onclick=()=>{ runs++; document.title='Ran '+runs };
                    const appFixture={name:'main world'};
                    </script>"#
                        .into()
                } else if req.starts_with("GET /guide ") {
                    "<h1>Destination guide</h1>".into()
                } else if req.starts_with("GET /app ") {
                    r#"<!doctype html><body style="background:navy">
                    <a href="/terms" style="display:block;padding:20px">Terms</a>
                    <script>
                    document.querySelector('a').onclick = event => {
                        event.preventDefault();
                        history.pushState({}, '', '/terms');
                        document.body.innerHTML = '<main style="margin-left:35%"><h1>Terms</h1>'
                            + 'Client-side page content. '.repeat(500) + '</main>';
                        new PerformanceObserver((entries, observer) => {
                            if (entries.getEntries().some(e => e.name.endsWith('/terms'))) {
                                observer.disconnect();
                                document.body.style.background = 'lime';
                            }
                        }).observe({type:'soft-navigation', buffered:true});
                    };
                    </script>"#
                        .to_owned()
                } else {
                    format!(
                        "<style>body{{background:{color};height:300vh;margin:0}}input,button{{height:40px;width:100px;box-sizing:border-box}}</style><input id=q><button onclick=\"if(q.value==='Radarβ')document.body.style.background='blue'\">Apply</button><script>onscroll=()=>document.body.style.background='yellow'</script>"
                    )
                };
                let set = if seed {
                    "Set-Cookie: login=radar; Max-Age=3600; Path=/; HttpOnly\r\n"
                } else {
                    ""
                };
                let _=socket.write_all(format!("HTTP/1.1 200 OK\r\n{set}Content-Type: text/html; charset=utf-8\r\nCache-Control: no-store\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",body.len()).as_bytes()).await;
            });
        }
    });
    format!("http://{addr}")
}
async fn act(t: &AgentTab, v: Value) -> Result<(Value, Option<Vec<u8>>)> {
    t.call(&v.to_string(), &CancellationToken::new()).await
}
async fn see(t: &AgentTab, url: &str, rgb: [u8; 3]) {
    let mut last = None;
    loop {
        let (v, png) = act(t, json!({"action":"screenshot"})).await.unwrap();
        let img = image::load_from_memory(&png.unwrap()).unwrap().to_rgb8();
        let pixel = img.get_pixel(240, 150).0;
        if v["url"] == url && pixel == rgb {
            return;
        }
        let observed = (v["url"].clone(), pixel);
        if last.as_ref() != Some(&observed) {
            eprintln!("Tab {} waiting for {url} {rgb:?}; saw {observed:?}", t.id);
            last = Some(observed);
        }
    }
}
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires packaged CEF helper and Linux renderer sandbox; run just browser-smoke"]
async fn native_browser_spa_link_keeps_rendering() {
    let dir = tempfile::tempdir().unwrap();
    let store = crate::store::Store::open(dir.path().join("state")).unwrap();
    let tab = AgentTab {
        browser: Browser::new(store).unwrap(),
        id: "spa".into(),
        project: dir.path().into(),
    };
    tab.browser.show(&tab.id, &tab.project).unwrap();
    let server = fixture().await;
    let app = format!("{server}/app");
    act(&tab, json!({"action":"navigate","url":app}))
        .await
        .unwrap();
    see(&tab, &app, [0, 0, 128]).await;
    act(&tab, json!({"action":"click","x":40,"y":30}))
        .await
        .unwrap();
    see(&tab, &format!("{server}/terms"), [0, 255, 0]).await;
    tab.browser.shutdown().unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires packaged CEF helper and Linux renderer sandbox; run just browser-smoke"]
async fn native_browser_session_lifecycle() {
    let dir = tempfile::tempdir().unwrap();
    let (main, tree) = worktrees(dir.path());
    let root = crate::store::Store::open(dir.path().join("state")).unwrap();
    let b = Browser::new(root.clone()).unwrap();
    let session = |path: &Path| {
        let session = crate::store::Session::new(path.into(), &Default::default());
        root.save_session(&session).unwrap();
        AgentTab {
            browser: b.clone(),
            id: session.id,
            project: path.into(),
        }
    };
    let a = session(&main);
    let other = session(&tree);
    let server = fixture().await;
    let seed = format!("{server}/seed");
    let check = format!("{server}/check");
    act(&a, json!({"action":"navigate","url":seed}))
        .await
        .unwrap();
    see(&a, &seed, [0, 255, 0]).await;
    b.show(&a.id, &main).unwrap();
    act(&a, json!({"action":"click","x":40,"y":18}))
        .await
        .unwrap();
    act(&a, json!({"action":"type","text":"Radarβ"}))
        .await
        .unwrap();
    act(&a, json!({"action":"click","x":155,"y":18}))
        .await
        .unwrap();
    see(&a, &seed, [0, 0, 255]).await;
    assert!(b.frame(&a.id, None).unwrap().is_some());
    b.hide(&a.id);
    b.control(&a.id, true).unwrap();
    for v in [
        json!({"action":"screenshot"}),
        json!({"action":"navigate","url":check}),
    ] {
        assert!(act(&a, v).await.is_err());
    }
    act(&other, json!({"action":"navigate","url":check}))
        .await
        .unwrap();
    see(&other, &check, [0, 255, 0]).await;
    b.control(&a.id, false).unwrap();
    see(&a, &seed, [0, 0, 255]).await;
    act(&a, json!({"action":"scroll","x":240,"y":150,"dy":-300}))
        .await
        .unwrap();
    see(&a, &seed, [255, 255, 0]).await;
    let private = session(&main);
    b.set_isolated(&private.id, true).unwrap();
    let unrelated = session(dir.path());
    for tab in [&private, &unrelated] {
        act(tab, json!({"action":"navigate","url":check}))
            .await
            .unwrap();
        see(tab, &check, [255, 0, 0]).await;
    }
    b.close(&a.id);
    see(&other, &check, [0, 255, 0]).await;
    b.control(&a.id, true).unwrap();
    b.shutdown().unwrap();
    let fresh = AgentTab {
        browser: Browser::new(root).unwrap(),
        id: "after-restart".into(),
        project: tree,
    };
    act(&fresh, json!({"action":"navigate","url":check}))
        .await
        .unwrap();
    see(&fresh, &check, [0, 255, 0]).await;
    let locked = AgentTab {
        browser: fresh.browser.clone(),
        ..a
    };
    assert!(act(&locked, json!({"action":"screenshot"})).await.is_err());
    let incognito = AgentTab {
        browser: fresh.browser.clone(),
        ..private
    };
    act(&incognito, json!({"action":"navigate","url":check}))
        .await
        .unwrap();
    see(&incognito, &check, [255, 0, 0]).await;
    fresh.browser.shutdown().unwrap();
}

fn visible_session() -> Result<(tempfile::TempDir, AgentTab)> {
    let dir = tempfile::tempdir()?;
    let store = crate::store::Store::open(dir.path().join("state"))?;
    let session = crate::store::Session::new(dir.path().to_owned(), &Default::default());
    store.save_session(&session)?;
    let tab = AgentTab {
        browser: Browser::new(store)?,
        id: session.id,
        project: dir.path().into(),
    };
    tab.browser.show(&tab.id, &tab.project)?;
    Ok((dir, tab))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires packaged CEF helper and Linux renderer sandbox; run just browser-smoke"]
async fn native_browser_responsive_accessibility_and_waits() -> Result<()> {
    let (_dir, tab) = visible_session()?;
    let server = fixture().await;
    let page = format!("{server}/mobile");
    let dest = format!("{server}/guide");
    let wait = |role: &str, name: &str| json!({"action":"wait","role":role,"name":name});
    let inspect = json!({"action":"inspect"});
    let reference = |v: &Value, role: &str, name: &str| {
        v["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .find(|n| n["role"] == role && n["name"] == name)
            .unwrap_or_else(|| panic!("Missing {role} {name}: {v}"))["ref"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    tab.browser.user(
        &tab.id,
        UserCommand::Size {
            width: 900,
            height: 650,
            scale: 1.0,
        },
    )?;
    act(&tab, json!({"action":"navigate","url":page})).await?;
    act(&tab, wait("heading", "900/650/1")).await?;
    act(&tab, json!({"action":"viewport","width":390,"height":844})).await?;
    tab.browser.user(
        &tab.id,
        UserCommand::Size {
            width: 960,
            height: 600,
            scale: 1.5,
        },
    )?;
    act(&tab, wait("heading", "390/844/1")).await?;
    assert_eq!(tab.browser.status(&tab.id).viewport, Some((390, 844)));
    let (shot, _) = act(&tab, json!({"action":"screenshot"})).await?;
    assert_eq!(
        (shot["width"].as_u64(), shot["height"].as_u64()),
        (Some(390), Some(844))
    );
    let tree = act(&tab, inspect.clone()).await?.0;
    let menu = reference(&tree, "button", "Menu");
    act(&tab, json!({"action":"click","ref":menu})).await?;
    act(
        &tab,
        json!({"action":"wait","role":"button","name":"Menu","state":"disappeared"}),
    )
    .await?;
    assert!(
        act(&tab, json!({"action":"click","ref":menu}))
            .await
            .is_err()
    );
    let tree = act(&tab, inspect.clone()).await?.0;
    for private in ["PASSWORD_SECRET", "Frame-only action"] {
        assert!(!tree.to_string().contains(private));
    }
    let qty = reference(&tree, "spinbutton", "Quantity");
    assert!(
        act(
            &tab,
            json!({"action":"fill","ref":qty,"text":"not a number"})
        )
        .await
        .is_err()
    );
    assert_eq!(
        act(&tab, json!({"action":"evaluate","expression":"qty.value"}))
            .await?
            .0["value"],
        "12"
    );
    act(&tab, json!({"action":"fill","ref":qty,"text":"42"})).await?;
    assert_eq!(
        act(&tab, json!({"action":"evaluate","expression":"qty.value"}))
            .await?
            .0["value"],
        "42"
    );
    let email = reference(&tree, "textbox", "Email");
    act(
        &tab,
        json!({"action":"fill","ref":email,"text":"reader@example.org"}),
    )
    .await?;
    act(
        &tab,
        json!({"action":"wait","role":"button","name":"Apply","state":"enabled"}),
    )
    .await?;
    let link = reference(&tree, "link", "Guide");
    act(&tab, json!({"action":"click","ref":link})).await?;
    act(&tab, json!({"action":"wait","url":dest})).await?;
    act(&tab, wait("heading", "Destination guide")).await?;
    assert!(
        act(
            &tab,
            json!({"action":"fill","ref":email,"text":"wrong document"})
        )
        .await
        .is_err()
    );
    let timeout = act(
        &tab,
        json!({"action":"wait","role":"heading","name":"Not here","timeout_ms":100}),
    )
    .await
    .unwrap_err();
    assert!(timeout.to_string().contains("Not here"));
    act(&tab, json!({"action":"viewport","mode":"fit"})).await?;
    let (shot, _) = act(&tab, json!({"action":"screenshot"})).await?;
    assert_eq!(
        (shot["width"].as_u64(), shot["height"].as_u64()),
        (Some(1440), Some(900))
    );
    let pending = act(
        &tab,
        json!({"action":"wait","role":"heading","name":"Not here","timeout_ms":60000}),
    );
    tokio::pin!(pending);
    assert!(futures_util::poll!(&mut pending).is_pending());
    tab.browser.control(&tab.id, true)?;
    assert!(pending.await.is_err());
    assert!(act(&tab, inspect).await.is_err());
    tab.browser.shutdown()
}

#[test]
fn oversized_snapshot_is_complete_private_json() {
    use std::os::unix::fs::PermissionsExt;
    let original = json!({"url":"about:blank","nodes":[{"role":"text","name":"世界".repeat(20_000)},{"role":"button","ref":"last"}]});
    let mut value = original.clone();
    externalize_snapshot(&mut value);
    let file = Path::new(value["snapshot_file"].as_str().unwrap());
    assert!(file.starts_with("/tmp"));
    let bytes = fs::read(file).unwrap();
    assert_eq!(value["bytes"], bytes.len());
    assert_eq!(fs::metadata(file).unwrap().permissions().mode() & 0o077, 0);
    assert_eq!(serde_json::from_slice::<Value>(&bytes).unwrap(), original);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires packaged CEF helper and Linux renderer sandbox; run just browser-smoke"]
async fn native_browser_main_world_evaluation() -> Result<()> {
    let (_dir, tab) = visible_session()?;
    let url = format!("{}/eval", fixture().await);
    act(&tab, json!({"action":"navigate","url":url})).await?;
    act(&tab, json!({"action":"wait","role":"button","name":"Run"})).await?;
    let eval = |s: &str| json!({"action":"evaluate","expression":s});
    for expression in ["run.click()", "Promise.resolve(undefined)"] {
        let v = act(&tab, eval(expression)).await?.0;
        assert_eq!(v["value_type"], "undefined");
        assert!(v.get("value").is_none());
    }
    let v = act(&tab, eval("new Promise(resolve=>queueMicrotask(()=>resolve({name:appFixture.name, missing:undefined, data:[document.title, runs, undefined, false]})))")).await?.0;
    assert_eq!(v["url"], url);
    assert_eq!(
        v["value"],
        json!({"name":"main world", "data":["Ran 1",1,null,false]})
    );
    let v = act(
        &tab,
        eval(r"({'\ud83d\ude80':'\\uD800',text:'\uD83C\uDF0D'})"),
    )
    .await?
    .0;
    assert_eq!(v["value"], json!({"🚀":r"\uD800", "text":"🌍"}));
    let v = act(
        &tab,
        eval("(()=>{JSON.stringify=()=>'{broken}';return {fraction:1.4000000000000001, negZero:-0}})()"),
    )
    .await?
    .0;
    assert_eq!(v["value"]["fraction"].as_f64(), Some(1.4000000000000001));
    assert_eq!(v["value"]["negZero"], json!(0));
    assert!(
        act(&tab, json!({"action":"click","x":-1,"y":10}))
            .await
            .is_err()
    );
    for (expression, expected) in [
        (
            "(()=>{throw Error('broken calculation')})()",
            "broken calculation",
        ),
        ("Promise.reject(Error('broken later'))", "broken later"),
    ] {
        let err = act(&tab, eval(expression)).await.unwrap_err();
        assert!(err.to_string().contains(expected), "{err}");
    }
    for expression in [
        "({nested: document.body})",
        "(()=>{const a={};a.self=a;return a})()",
        "[,undefined]",
        "({get answer(){return undefined}})",
        "new Number(42)",
        r"'prefix\uD800'",
        r"'\udc00'",
        r"'\ud800\u0041'",
        "({'\\uD800':'first','\\uD801':'second'})",
    ] {
        assert!(act(&tab, eval(expression)).await.is_err(), "{expression}");
    }
    let v = act(&tab, eval("({body:'界'.repeat(20000),tail:42})"))
        .await?
        .0;
    let path = Path::new(v["result_file"].as_str().unwrap());
    assert!(path.starts_with("/tmp"));
    use std::os::unix::fs::PermissionsExt;
    assert_eq!(fs::metadata(path)?.permissions().mode() & 0o077, 0);
    let bytes = fs::read(path)?;
    assert_eq!(v["bytes"], bytes.len());
    assert_eq!(
        serde_json::from_slice::<Value>(&bytes)?,
        json!({"body":"界".repeat(20000),"tail":42})
    );
    let mut never = eval("new Promise(()=>{})");
    never["timeout_ms"] = json!(80);
    assert!(act(&tab, never).await.is_err());
    let huge_error = act(&tab, eval("Promise.reject('z'.repeat(80000)+'\\0TAIL')"))
        .await
        .unwrap_err()
        .to_string();
    let (_, error_path) = huge_error.rsplit_once(": ").expect("preserved error path");
    assert_eq!(
        fs::read_to_string(error_path)?,
        format!("Page evaluation: {}\0TAIL", "z".repeat(80000))
    );

    let mut busy = eval("(()=>{for (;;) {} })()");
    busy["timeout_ms"] = json!(30);
    assert!(act(&tab, busy).await.is_err());
    let pending = act(
        &tab,
        eval("new Promise(resolve=>{run.click();globalThis.resolveLate=resolve})"),
    );
    tokio::pin!(pending);
    assert!(futures_util::poll!(&mut pending).is_pending());
    act(
        &tab,
        json!({"action":"wait","role":"document","name":"Ran 2"}),
    )
    .await?;
    tab.browser.control(&tab.id, true)?;
    assert!(pending.await.is_err());
    assert!(act(&tab, eval("run.click()")).await.is_err());
    tab.browser.control(&tab.id, false)?;
    assert_eq!(
        act(&tab, eval("(resolveLate('obsolete result'),runs)"))
            .await?
            .0["value"],
        2
    );
    tab.browser.shutdown()
}
