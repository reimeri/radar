use crate::store::Store;
use std::{path::PathBuf, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
    sync::mpsc,
};

pub type ClockStep = (Duration, tokio::sync::oneshot::Sender<()>);

pub fn activity(store: &Store) -> crate::store::activity::Report {
    let today = chrono::Local::now().date_naive();
    store
        .activity_report(&crate::store::activity::Filter::new(
            today.pred_opt().unwrap()..=today,
        ))
        .unwrap()
}

#[derive(Clone, Default)]
pub struct FixtureClock(pub Option<mpsc::UnboundedSender<ClockStep>>);
impl FixtureClock {
    pub async fn sleep(&self, duration: Duration) {
        if let Some(steps) = &self.0 {
            let (advance, wait) = tokio::sync::oneshot::channel();
            steps.send((duration, advance)).unwrap();
            wait.await.unwrap();
        }
    }
}

pub fn authenticated_store(root: PathBuf) -> Store {
    let store = Store::open(root).unwrap();
    store
        .write(
            "auth.json",
            &crate::auth::Credentials {
                access_token: "fixture-access".into(),
                refresh_token: "fixture-refresh".into(),
                expires_at: crate::store::now() + 3600,
                account_id: Some("fixture-account".into()),
                email: None,
            },
        )
        .unwrap();
    store
}

pub async fn until(
    mut changes: tokio::sync::watch::Receiver<()>,
    mut condition: impl FnMut() -> bool,
) {
    while !condition() {
        changes.changed().await.expect("test event source closed");
    }
}

pub async fn poll_until(mut condition: impl FnMut() -> bool) {
    tokio::time::timeout(Duration::from_secs(10), async {
        while !condition() {
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    })
    .await
    .expect("condition was not reached");
}

pub fn start_yielded_command(code: &crate::code_mode::CodeMode, cmd: &str, tty: bool) {
    let args = serde_json::json!({"cmd":cmd, "login":false, "tty":tty, "yield_time_ms":0});
    let result = code
        .exec_output(
            &format!("text(await tools.exec_command({args}));"),
            "outer",
            &crate::CancellationToken::new(),
        )
        .unwrap();
    assert!(!result.failed, "{}", result.summary());
    let Some(crate::media::Part::InputText { text }) = result.parts.last() else {
        panic!()
    };
    let command: serde_json::Value = serde_json::from_str(text).unwrap();
    assert!(command["session_id"].is_i64());
    assert!(command.get("exit_code").is_none());
}

pub fn fifo(path: &std::path::Path) {
    nix::unistd::mkfifo(
        path,
        nix::sys::stat::Mode::S_IRUSR | nix::sys::stat::Mode::S_IWUSR,
    )
    .unwrap();
}

pub async fn server(
    replies: impl IntoIterator<Item = (u16, String), IntoIter: Send + 'static>,
) -> (
    String,
    mpsc::UnboundedReceiver<String>,
    tokio::task::JoinHandle<()>,
) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let (tx, rx) = mpsc::unbounded_channel();
    let replies = replies.into_iter();
    let task = tokio::spawn(async move {
        for reply in replies {
            let (mut socket, _) = listener.accept().await.unwrap();
            let request = read_request(&mut socket).await;
            let (status, body) = reply;
            tx.send(request).unwrap();
            let response = format!(
                "HTTP/1.1 {status} Test\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            socket.write_all(response.as_bytes()).await.unwrap();
        }
    });
    (url, rx, task)
}
pub fn completed(output: serde_json::Value) -> String {
    format!(
        "{}\n\n",
        serde_json::json!({"type":"response.completed","response":{"status":"completed","output":output,"usage":{"input_tokens":37,"output_tokens":11}}})
    )
}

pub fn saved_output(notice: &str) -> Vec<u8> {
    use std::os::unix::fs::PermissionsExt;
    let path = notice
        .lines()
        .find_map(|line| line.strip_prefix("Path: "))
        .expect("complete output file path");
    assert!(path.starts_with("/tmp/radar-output-"), "{path}");
    let metadata = std::fs::metadata(path).unwrap();
    assert_eq!(metadata.permissions().mode() & 0o777, 0o600);
    assert!(
        notice.contains(&format!("({} bytes)", metadata.len())),
        "{notice}"
    );
    std::fs::read(path).unwrap()
}

pub fn header<'a>(request: &'a str, name: &str) -> Option<&'a str> {
    request
        .split_once("\r\n\r\n")
        .unwrap()
        .0
        .lines()
        .skip(1)
        .filter_map(|line| line.split_once(':'))
        .find(|(field, _)| field.eq_ignore_ascii_case(name))
        .map(|(_, value)| value.trim())
}

pub async fn read_request(socket: &mut tokio::net::TcpStream) -> String {
    String::from_utf8(read_request_bytes(socket).await).unwrap()
}

pub async fn read_request_bytes(socket: &mut tokio::net::TcpStream) -> Vec<u8> {
    let mut bytes = vec![];
    let header_end = loop {
        let mut buffer = [0; 4096];
        let n = socket.read(&mut buffer).await.unwrap();
        assert!(n > 0);
        bytes.extend_from_slice(&buffer[..n]);
        if let Some(end) = bytes.windows(4).position(|v| v == b"\r\n\r\n") {
            break end + 4;
        }
    };
    let headers = String::from_utf8_lossy(&bytes[..header_end]);
    let length: usize = header(&headers, "content-length")
        .unwrap_or("0")
        .parse()
        .unwrap();
    while bytes.len() < header_end + length {
        let mut buffer = [0; 4096];
        let n = socket.read(&mut buffer).await.unwrap();
        assert!(n > 0);
        bytes.extend_from_slice(&buffer[..n]);
    }
    bytes
}

mod websocket;
pub use websocket::{StreamingRequest, gated_server, streaming_server, ws_server};
