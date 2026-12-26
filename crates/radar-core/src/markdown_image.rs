use anyhow::{Context, Result, bail};
use reqwest::Url;
use std::{
    io::Read,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub enum Source {
    File(PathBuf),
    Remote(Url),
}
impl Source {
    pub fn resolve(workspace: &Path, uri: &str) -> Result<Self> {
        if uri.is_empty() {
            bail!("Image destination is empty");
        }
        let base = Url::from_directory_path(workspace)
            .map_err(|()| anyhow::anyhow!("Image workspace must be an absolute path"))?;
        let url = base.join(uri).context("Invalid image URL")?;
        match url.scheme() {
            "file" => {
                Ok(Self::File(url.to_file_path().map_err(|()| {
                    anyhow::anyhow!("Expected a local file:// URL")
                })?))
            }
            "http" | "https" => {
                if !url.username().is_empty() || url.password().is_some() {
                    bail!("Image URLs with embedded credentials are not supported");
                }
                Ok(Self::Remote(url))
            }
            _ => bail!(
                "Unsupported image source; use a local path, file://, http:// or https:// URL"
            ),
        }
    }
    pub async fn read_with_dimensions(
        self,
        dimensions: impl Fn((u32, u32)) + Send + Sync + 'static,
    ) -> Result<Vec<u8>> {
        self.read_with_dimensions_limit(dimensions, crate::media::MAX_BYTES)
            .await
    }

    async fn read_with_dimensions_limit(
        self,
        dimensions: impl Fn((u32, u32)) + Send + Sync + 'static,
        max_bytes: usize,
    ) -> Result<Vec<u8>> {
        let dimensions = Arc::new(dimensions);
        match self {
            Self::File(path) => {
                tokio::task::spawn_blocking(move || {
                    let mut file = crate::open_regular(&path)?;
                    let mut bytes = Vec::new();
                    let mut chunk = [0; 8192];
                    let mut probe = Probe::default();
                    loop {
                        let count = file.read(&mut chunk)?;
                        if count == 0 {
                            break;
                        }
                        if bytes.len() + count > max_bytes {
                            bail!("Image exceeds the {} byte limit", max_bytes);
                        }
                        bytes.extend_from_slice(&chunk[..count]);
                        if probe.ready(bytes.len()) {
                            probe.inspect(&bytes, &*dimensions);
                        }
                    }
                    if !probe.found {
                        probe.inspect(&bytes, &*dimensions);
                    }
                    Ok(bytes)
                })
                .await?
            }
            Self::Remote(url) => {
                static CLIENT: tokio::sync::OnceCell<reqwest::Client> =
                    tokio::sync::OnceCell::const_new();
                let client = CLIENT
                    .get_or_try_init(|| async {
                        reqwest::Client::builder()
                            .timeout(Duration::from_secs(30))
                            .redirect(reqwest::redirect::Policy::custom(|attempt| {
                                let url = attempt.url();
                                if attempt.previous().len() >= 5 {
                                    attempt.error("Too many image redirects")
                                } else if !matches!(url.scheme(), "http" | "https")
                                    || !url.username().is_empty()
                                    || url.password().is_some()
                                {
                                    attempt.error("Unsupported image redirect")
                                } else {
                                    attempt.follow()
                                }
                            }))
                            .build()
                    })
                    .await?;
                let mut response = client.get(url).send().await?.error_for_status()?;
                if !response.status().is_success() {
                    bail!(
                        "Image request returned HTTP {} without a usable redirect",
                        response.status()
                    );
                }
                if response
                    .content_length()
                    .is_some_and(|n| n > max_bytes as u64)
                {
                    bail!("Image exceeds the {} byte limit", max_bytes);
                }
                let mut bytes = Vec::new();
                let mut probe = Probe::default();
                while let Some(chunk) = response.chunk().await? {
                    if bytes.len() + chunk.len() > max_bytes {
                        bail!("Image exceeds the {} byte limit", max_bytes);
                    }
                    bytes.extend_from_slice(&chunk);
                    if probe.ready(bytes.len()) {
                        let prefix = bytes[..bytes.len().min(PROBE_LIMIT)].to_vec();
                        let notify = dimensions.clone();
                        probe = tokio::task::spawn_blocking(move || {
                            probe.inspect(&prefix, &*notify);
                            probe
                        })
                        .await?;
                    }
                }
                tokio::task::spawn_blocking(move || {
                    if !probe.found {
                        probe.inspect(&bytes, &*dimensions);
                    }
                    bytes
                })
                .await
                .map_err(Into::into)
            }
        }
    }
}

const PROBE_LIMIT: usize = 1024 * 1024;
struct Probe {
    next: usize,
    found: bool,
}
impl Default for Probe {
    fn default() -> Self {
        Self {
            next: 1024,
            found: false,
        }
    }
}
impl Probe {
    fn ready(&self, length: usize) -> bool {
        !self.found && length >= self.next && self.next <= PROBE_LIMIT
    }
    fn inspect(&mut self, bytes: &[u8], notify: &impl Fn((u32, u32))) {
        if let Ok(dimensions) = crate::media::image_dimensions(bytes) {
            self.found = true;
            notify(dimensions);
        }
        self.next = bytes.len().max(self.next).saturating_mul(2);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::TcpListener,
    };

    #[tokio::test]
    async fn local_sources_resolve_against_the_conversation_not_process_directory() {
        let root = tempfile::tempdir().unwrap();
        let workspace = root.path().join("workspace");
        std::fs::create_dir(&workspace).unwrap();
        let path = root.path().join("image 界 #.png");
        std::fs::write(&path, b"local image bytes").unwrap();
        for uri in [
            "../image%20%E7%95%8C%20%23.png".to_owned(),
            Url::from_file_path(&path).unwrap().to_string(),
        ] {
            let source = Source::resolve(&workspace, &uri).unwrap();
            assert_eq!(source, Source::File(path.clone()));
            assert_eq!(
                source.read_with_dimensions(|_| {}).await.unwrap(),
                b"local image bytes"
            );
        }
        assert_eq!(
            Source::resolve(&workspace, "/tmp/image.png").unwrap(),
            Source::File("/tmp/image.png".into())
        );
        assert!(matches!(
            Source::resolve(&workspace, "https://example.com/image.png"),
            Ok(Source::Remote(_))
        ));
        for uri in [
            "",
            "data:image/png;base64,AA==",
            "ftp://example.com/a.png",
            "file://remote/a.png",
            "https://user:secret@example.com/a.png",
        ] {
            assert!(Source::resolve(&workspace, uri).is_err(), "{uri}");
        }
        std::fs::remove_file(&path).unwrap();
        assert!(
            Source::File(path)
                .read_with_dimensions(|_| {})
                .await
                .is_err()
        );
        assert!(
            Source::File(workspace)
                .read_with_dimensions(|_| {})
                .await
                .is_err()
        );
    }

    async fn serve(headers: String, body: Vec<u8>) -> (String, tokio::task::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/image", listener.local_addr().unwrap());
        let job = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = Vec::new();
            while !request.ends_with(b"\r\n\r\n") {
                request.push(socket.read_u8().await.unwrap());
            }
            socket.write_all(headers.as_bytes()).await.unwrap();
            let _ = socket.write_all(&body).await;
        });
        (url, job)
    }
    async fn fetch(url: &str, max_bytes: usize) -> Result<Vec<u8>> {
        Source::resolve(Path::new("/workspace"), url)?
            .read_with_dimensions_limit(|_| {}, max_bytes)
            .await
    }
    #[tokio::test]
    async fn remote_dimensions_arrive_while_pixel_download_is_still_blocked() {
        let pixels = image::RgbImage::from_fn(257, 113, |x, y| {
            image::Rgb([(x * 31 + y * 17) as u8, (x * y) as u8, (x ^ y) as u8])
        });
        let mut encoded = std::io::Cursor::new(Vec::new());
        pixels
            .write_to(&mut encoded, image::ImageFormat::Png)
            .unwrap();
        let png = encoded.into_inner();
        let split = Probe::default().next;
        assert!(png.len() > split);
        assert!(crate::media::decode_image(&png[..split]).is_err());
        let expected = png.clone();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/image", listener.local_addr().unwrap());
        let (release, blocked) = tokio::sync::oneshot::channel();
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = Vec::new();
            while !request.ends_with(b"\r\n\r\n") {
                request.push(socket.read_u8().await.unwrap());
            }
            socket
                .write_all(
                    format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n", png.len()).as_bytes(),
                )
                .await
                .unwrap();
            socket.write_all(&png[..split]).await.unwrap();
            blocked.await.unwrap();
            socket.write_all(&png[split..]).await.unwrap();
        });
        let (notify, mut dimensions) = tokio::sync::mpsc::unbounded_channel();
        let reading = tokio::spawn(async move {
            Source::resolve(Path::new("/workspace"), &url)
                .unwrap()
                .read_with_dimensions(move |size| {
                    notify.send(size).unwrap();
                })
                .await
        });
        let size = dimensions.recv().await.unwrap();
        assert_eq!(size, (257, 113));
        assert!(
            !reading.is_finished(),
            "metadata must not wait for the whole download"
        );
        release.send(()).unwrap();
        assert_eq!(reading.await.unwrap().unwrap(), expected);
        assert!(
            dimensions.recv().await.is_none(),
            "one metadata event per source load"
        );
        server.await.unwrap();
    }

    #[tokio::test]
    async fn remote_byte_limit_applies_with_and_without_content_length() {
        let limit = 1024;
        for declared in [true, false] {
            for length in [limit, limit + 1] {
                let body = vec![b'x'; length];
                let header = if declared {
                    format!("Content-Length: {length}\r\n")
                } else {
                    String::new()
                };
                let (url, job) = serve(
                    format!("HTTP/1.1 200 OK\r\n{header}Connection: close\r\n\r\n"),
                    body.clone(),
                )
                .await;
                let result = fetch(&url, limit).await;
                if length == limit {
                    assert_eq!(result.unwrap(), body);
                } else {
                    assert!(!result.unwrap_err().is::<reqwest::Error>());
                }
                job.await.unwrap();
            }
        }
    }
}
