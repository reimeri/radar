use crate::{
    auth::Auth,
    media::{self, Media, MediaStore},
    output::{self, ResponseBody},
    store::{Catalog, Store},
};
use anyhow::{Context, Result, bail};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    fs::{self, File, OpenOptions},
    io::Write,
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use tokio_util::sync::CancellationToken;

pub const DEFAULT_API_MODEL: &str = "gpt-image-2.6-sunburst";
const CODEX_MODEL: &str = "gpt-image-2";
pub const QUALITIES: &[&str] = &["auto", "low", "medium", "high", "xhigh", "max"];
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Backend {
    #[default]
    Codex,
    Api,
}
impl std::fmt::Display for Backend {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Codex => "Codex subscription",
            Self::Api => "OpenAI API",
        })
    }
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Settings {
    pub backend: Backend,
    pub model: String,
    pub quality: String,
}
impl Default for Settings {
    fn default() -> Self {
        Self {
            backend: Backend::Codex,
            model: DEFAULT_API_MODEL.into(),
            quality: "auto".into(),
        }
    }
}
impl Settings {
    pub fn valid_model_id(&self) -> bool {
        !self.model.is_empty() && !self.model.chars().any(char::is_whitespace)
    }

    pub fn validate(&self) -> Result<()> {
        if !self.valid_model_id() {
            bail!("Enter an API image model ID without whitespace");
        }
        if !QUALITIES.contains(&self.quality.as_str()) {
            bail!("Choose an image quality from the selector");
        }
        Ok(())
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ViewArgs {
    path: PathBuf,
}
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Args {
    prompt: String,
    output_path: PathBuf,
    #[serde(default)]
    transparent_background: bool,
    referenced_image_paths: Option<Vec<PathBuf>>,
    num_last_images_to_include: Option<usize>,
    gif: Option<Gif>,
}
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Gif {
    frame_count: Option<u32>,
    frame_duration_ms: Option<u32>,
}
impl Args {
    fn validate(&self) -> Result<()> {
        if self.prompt.trim().is_empty() {
            bail!("prompt must not be empty");
        }
        let extension = if self.gif.is_some() { "gif" } else { "png" };
        if self.output_path.extension().and_then(|v| v.to_str()) != Some(extension) {
            bail!(
                "output_path must end in .{extension} {}. Change the extension or change the gif argument. No generation request was sent.",
                if self.gif.is_some() {
                    "when gif is supplied"
                } else {
                    "when gif is omitted"
                }
            );
        }
        let paths = self.referenced_image_paths.as_deref().unwrap_or(&[]);
        if paths.len() > 5 {
            bail!("referenced_image_paths accepts at most 5 images");
        }
        if paths.iter().any(|p| !p.is_absolute()) {
            bail!(
                "referenced_image_paths must contain absolute local paths; resolve them against the calling workspace"
            );
        }
        if let Some(count) = self.num_last_images_to_include {
            if !(1..=5).contains(&count) {
                bail!("num_last_images_to_include must be between 1 and 5");
            }
            if !paths.is_empty() {
                bail!(
                    "Provide only one of referenced_image_paths or num_last_images_to_include, not both"
                );
            }
        }
        if let Some(gif) = &self.gif {
            if gif.frame_count.is_some_and(|v| !(2..=16).contains(&v)) {
                bail!("gif.frame_count must be 2–16 (default 9)");
            }
            if gif
                .frame_duration_ms
                .is_some_and(|v| !(20..=2000).contains(&v))
            {
                bail!("gif.frame_duration_ms must be 20–2000 (default 200)");
            }
        }
        Ok(())
    }
}

pub struct ToolResult {
    pub value: Value,
    pub text: String,
    pub media: Media,
}
pub type History = Arc<dyn Fn() -> Result<crate::store::Session> + Send + Sync>;
static LOCAL_VIEWS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(2);
static GENERATIONS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(2);
pub struct ImageTools {
    pub media: Arc<MediaStore>,
    pub generation: bool,
    store: Store,
    auth: Arc<Auth>,
    workspace: PathBuf,
    history: History,
    client: reqwest::Client,
    codex_endpoint: String,
    api_endpoint: String,
}
impl ImageTools {
    pub fn new(
        store: Store,
        auth: Arc<Auth>,
        workspace: PathBuf,
        session: &str,
        generation: bool,
        history: History,
        client: reqwest::Client,
    ) -> Self {
        Self {
            media: Arc::new(MediaStore::new(store.root().join("media").join(session))),
            generation,
            store,
            auth,
            workspace,
            history,
            client,
            codex_endpoint: "https://chatgpt.com/backend-api/codex/images".into(),
            api_endpoint: "https://api.openai.com/v1/images".into(),
        }
    }
    pub fn client() -> Result<reqwest::Client> {
        Ok(reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(20))
            .timeout(Duration::from_secs(600))
            .build()?)
    }
    pub fn audio_supported(&self) -> Result<bool> {
        Ok(crate::models::model(&(self.history)()?.model).is_some_and(|m| m.audio_input))
    }
    pub async fn call(
        &self,
        name: &str,
        args: &str,
        request: &str,
        cancel: &CancellationToken,
    ) -> Result<ToolResult> {
        let permits = if name == "view_image" {
            &LOCAL_VIEWS
        } else {
            &GENERATIONS
        };
        let permit = tokio::select! {
            biased;
            _ = cancel.cancelled() => bail!("Image tool cancelled before dispatch"),
            permit = permits.acquire() => permit.expect("image semaphore"),
        };
        match name {
            "view_image" => {
                let args: ViewArgs = serde_json::from_str(args)
                    .context("view_image expects {path: string}; there is no detail argument")?;
                let path = self.workspace.join(args.path);
                let store = self.media.clone();
                tokio::task::spawn_blocking(move || {
                    let _permit = permit;
                    let bytes = media::read(&path)?;
                    let media = store.image(&bytes)?;
                    let text = format!(
                        "Viewed {}. {}{}",
                        path.display(),
                        media.description(),
                        animation_notice(&media)
                    );
                    Ok(ToolResult {
                        value: json!({"image_url":format!("data:{};base64,{}",media.mime,STANDARD.encode(&bytes))}),
                        text,
                        media,
                    })
                })
                .await?
            }
            "image_gen__imagegen" if self.generation => self.generate(args, request, cancel).await,
            _ => bail!("Image generation is only available to the main agent"),
        }
    }
    async fn generate(
        &self,
        args: &str,
        request: &str,
        cancel: &CancellationToken,
    ) -> Result<ToolResult> {
        let args_str = args.to_owned();
        let workspace = self.workspace.clone();
        let store = self.store.clone();
        let history_fn = self.history.clone();
        let codex_endpoint = self.codex_endpoint.clone();
        let api_endpoint = self.api_endpoint.clone();
        let (destination, settings, key, model, url, is_gif, body) =
            tokio::task::spawn_blocking(move || -> Result<_> {
                let args: Args = serde_json::from_str(&args_str).context("Invalid image_gen__imagegen arguments; prompt and output_path are required. No generation request was sent")?;
                args.validate()?;
                let destination =
                    Destination::new(&workspace.join(&args.output_path), store.root())?;
                let catalog: Catalog = store.read_optional("settings.json")?.unwrap_or_default();
                let settings = catalog.settings.images;
                settings.validate()?;
                let mut images = Vec::new();
                if let Some(count) = args.num_last_images_to_include {
                    let session = (history_fn)()?;
                    let history = session.input.iter().chain(
                        session
                            .in_progress_response
                            .iter()
                            .flat_map(|progress| {
                                progress.items.values().chain(progress.results.values())
                            }),
                    );
                    for m in media::recent(history.cloned(), count)? {
                        if m.mime == "image/gif" {
                            bail!(
                                "Recent image is a GIF. Create and reference a regular-grid spritesheet for GIF editing, not the animation itself. No request was sent"
                            );
                        }
                        images.push(json!({"image_url":m.data_url()?}));
                    }
                } else {
                    for path in args.referenced_image_paths.as_deref().unwrap_or(&[]) {
                        let bytes = media::read(path)?;
                        if image::guess_format(&bytes)? == image::ImageFormat::Gif {
                            bail!(
                                "Do not pass a GIF directly as an edit reference. Inspect its frames and create a regular-grid spritesheet, then reference the spritesheet and set gif."
                            );
                        }
                        let (_, format) = media::validated_image(&bytes)?;
                        images.push(json!({
                            "image_url": format!("data:{};base64,{}", format.to_mime_type(), STANDARD.encode(&bytes))
                        }));
                    }
                }
                let edit = !images.is_empty();
                let model = match settings.backend {
                    Backend::Codex => CODEX_MODEL.to_owned(),
                    Backend::Api => settings.model.clone(),
                };
                let is_gif = args.gif.is_some();
                let mut body = json!({
                    "prompt": args.prompt,
                    "model": model,
                    "quality": settings.quality,
                    "size": "auto",
                    "background": if args.transparent_background { "transparent" } else { "opaque" },
                    "n": 1,
                    "output_format": if is_gif { "gif" } else { "png" }
                });
                if edit {
                    body["images"] = Value::Array(images);
                }
                if let Some(gif) = args.gif {
                    body["frame_count"] = json!(gif.frame_count.unwrap_or(9));
                    body["frame_duration_ms"] = json!(gif.frame_duration_ms.unwrap_or(200));
                }
                let endpoint = match settings.backend {
                    Backend::Codex => codex_endpoint,
                    Backend::Api => api_endpoint,
                };
                let url = format!("{endpoint}/{}", if edit { "edits" } else { "generations" });
                let key = if settings.backend == Backend::Api {
                    Some(store.api_key()?.context("Set an OpenAI API key in Settings → Account before using the API image backend. No request was sent")?)
                } else {
                    None
                };
                Ok((destination, settings, key, model, url, is_gif, body))
            })
            .await??;
        let mut credentials = if settings.backend == Backend::Codex {
            Some(self.auth.token(None).await?)
        } else {
            None
        };
        let mut refreshed = false;
        let response = loop {
            if cancel.is_cancelled() {
                bail!("Generation cancelled before dispatch; no new request was sent");
            }
            let secret = credentials
                .as_ref()
                .map(|c| c.access_token.as_str())
                .or(key.as_deref())
                .expect("selected credentials");
            let mut post = self
                .client
                .post(&url)
                .bearer_auth(secret)
                .header("originator", "radar")
                .header("x-codex-image-turn-id", request)
                .json(&body);
            if let Some(account) = credentials.as_ref().and_then(|c| c.account_id.as_deref()) {
                post = post.header("chatgpt-account-id", account);
            }
            let response = tokio::select! { biased; _=cancel.cancelled()=>bail!("Generation cancelled after dispatch. Remote work/charges may continue; no automatic retry was made. Check {} before retrying.",destination.path.display()), result=post.send()=>result.context("Image request outcome is unknown; no automatic retry was made. Check the output path and account usage before retrying")? };
            if response.status() == reqwest::StatusCode::UNAUTHORIZED
                && credentials.is_some()
                && !refreshed
            {
                credentials = Some(
                    self.auth
                        .token(credentials.as_ref().map(|c| c.access_token.as_str()))
                        .await?,
                );
                refreshed = true;
                continue;
            }
            break response;
        };
        drop(body);
        let status = response.status();
        let tokens: Vec<_> = key
            .into_iter()
            .chain(
                credentials
                    .into_iter()
                    .flat_map(|c| [c.access_token, c.refresh_token]),
            )
            .collect();
        let secrets: Vec<_> = tokens.iter().map(String::as_bytes).collect();
        let limit = media::MAX_BYTES.div_ceil(3) * 4 + 1024 * 1024;
        let received = tokio::select! {
            biased;
            _ = cancel.cancelled() => bail!("Generation cancelled while receiving the result. Remote usage may have been consumed; do not blindly repeat the request"),
            result = output::receive_response(response, limit, &secrets) => result?,
        };
        let media_store = self.media.clone();
        let cancel = cancel.clone();
        tokio::task::spawn_blocking(move || -> Result<ToolResult> {
            let raw = match received {
                ResponseBody::Complete(bytes) => bytes,
                ResponseBody::Interrupted(error, partial) => bail!(
                    "Image response interrupted: {error}. Outcome uncertain; no automatic retry was made. Received only a partial response: {}",
                    output::preserve_bytes(&partial, 2000)
                ),
                ResponseBody::Oversized(notice) => bail!(
                    "Image response ({status}) exceeds the supported limit; remote usage may have been consumed. Do not regenerate blindly. Redacted response: {notice}"
                ),
            };
            let preserve_response = |error: anyhow::Error, raw| {
                let secrets: Vec<_> = tokens.iter().map(String::as_bytes).collect();
                let redacted = output::redact(raw, &secrets);
                let notice = output::preserve_bytes(&redacted, if status.is_success() { 0 } else { 2000 });
                anyhow::anyhow!("{error}. No automatic retry was made. Check the redacted response before regenerating: {notice}")
            };
            let (bytes, format) = match decode_result(status, &raw) {
                Ok(result) => result,
                Err(error) => return Err(preserve_response(error, raw)),
            };
            let expected = if is_gif {
                image::ImageFormat::Gif
            } else {
                image::ImageFormat::Png
            };
            if format != expected {
                bail!(
                    "Backend returned {format:?}, but {expected:?} was requested. No format fallback or file publication was performed. Recover the returned bytes without regenerating:\n{}",
                    crate::output::preserve_bytes(&bytes, 0)
                );
            }
            let media = media_store.image(&bytes).map_err(|error| {
                if error.is::<media::InvalidImage>() {
                    return preserve_response(error, raw);
                }
                let notice = output::preserve_bytes(&bytes, 0);
                anyhow::anyhow!("Generation completed but private media storage failed: {error:#}. Recover the generated bytes without regenerating:\n{notice}")
            })?;
            publish_result(
                &media_store,
                &destination,
                media,
                &bytes,
                &model,
                &settings.quality,
                &cancel,
            )
        })
        .await?
    }
}
fn decode_result(status: reqwest::StatusCode, raw: &[u8]) -> Result<(Vec<u8>, image::ImageFormat)> {
    if !status.is_success() {
        bail!(
            "Image backend rejected the request ({status}). Check credentials, account access, model, quality and GIF support"
        );
    }
    let response: Value =
        serde_json::from_slice(raw).context("Image backend returned invalid JSON")?;
    let encoded = response["data"][0]["b64_json"]
        .as_str()
        .context("Image backend returned no image data")?;
    let bytes = STANDARD
        .decode(encoded)
        .context("Image backend returned invalid base64")?;
    let format =
        image::guess_format(&bytes).context("Image backend returned invalid image data")?;
    Ok((bytes, format))
}

fn publish_result(
    media_store: &MediaStore,
    destination: &Destination,
    media: Media,
    bytes: &[u8],
    model: &str,
    quality: &str,
    cancel: &CancellationToken,
) -> Result<ToolResult> {
    media_store.while_live(|| {
        if cancel.is_cancelled() {
            bail!("Generation completed, but publication was cancelled");
        }
        destination.publish(bytes)
    }).map_err(|error| {
        let recovery = crate::output::preserve_bytes(bytes, 0);
        anyhow::anyhow!("Generation completed but output publication did not complete: {error:#}. Check {} (publication may precede a sync error). Recover the generated bytes below; do not regenerate:\n{recovery}", destination.path.display())
    })?;
    let hint = format!(
        "Saved {} (requested model {model}, quality {}).{}",
        destination.path.display(),
        quality,
        animation_notice(&media)
    );
    Ok(ToolResult {
        value: json!({"image_url":format!("data:{};base64,{}",media.mime,STANDARD.encode(bytes)),"output_hint":hint}),
        text: hint,
        media,
    })
}
pub fn animation_notice(media: &Media) -> &'static str {
    if media.mime == "image/gif" {
        " The saved GIF retains its animation; model image input is a static first-frame representation. Inspect extracted frames to assess motion; use a spritesheet for GIF edits."
    } else {
        ""
    }
}

pub(crate) struct Destination {
    pub path: PathBuf,
    parent_path: PathBuf,
    name: std::ffi::OsString,
}
impl Destination {
    pub fn new(path: &Path, store_root: &Path) -> Result<Self> {
        let parent_path = path
            .parent()
            .context("output_path needs a parent directory")?
            .canonicalize()
            .context("The output parent directory must already exist. Create it before generation; no request was sent")?;
        if !parent_path.is_dir() {
            bail!("Output parent is not a directory");
        }
        for directory in ["media", "note-images"] {
            let root = match store_root.join(directory).canonicalize() {
                Ok(root) => root,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                Err(e) => return Err(e.into()),
            };
            if parent_path.starts_with(&root) {
                bail!(
                    "Radar cleans up files under {}. Choose an output_path outside that directory; no generation request was sent",
                    root.display()
                );
            }
        }
        let name = path
            .file_name()
            .context("output_path must name a new file")?
            .to_owned();
        let full = parent_path.join(&name);
        match fs::symlink_metadata(&full) {
            Ok(_) => bail!(
                "output_path already exists (files and symlinks are never overwritten). Choose a new path; no request was sent"
            ),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
        rustix::fs::accessat(
            rustix::fs::CWD,
            &parent_path,
            rustix::fs::Access::WRITE_OK | rustix::fs::Access::EXEC_OK,
            rustix::fs::AtFlags::EACCESS,
        )
        .context("Output directory is not writable; choose another destination. No generation request was sent")?;
        Ok(Self {
            path: full,
            parent_path,
            name,
        })
    }
    pub fn publish(&self, bytes: &[u8]) -> Result<()> {
        let parent = File::open(&self.parent_path)?;
        let name = format!(".radar-media-{}.tmp", crate::store::id());
        let temp = self.parent_path.join(&name);
        let result = (|| {
            let mut file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&temp)?;
            file.write_all(bytes)?;
            file.sync_all()?;
            nix::fcntl::renameat2(
                &parent,
                name.as_str(),
                &parent,
                Path::new(&self.name),
                nix::fcntl::RenameFlags::RENAME_NOREPLACE,
            )?;
            parent.sync_all()?;
            Ok(())
        })();
        if result.is_err()
            && let Err(e) = fs::remove_file(&temp)
            && e.kind() != std::io::ErrorKind::NotFound
        {
            return Err(anyhow::anyhow!(
                "Publication failed: {result:?}; staging file cleanup failed at {}: {e}",
                temp.display()
            ));
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        media::tests::{gif, png},
        store::{Session, Settings as AppSettings},
        test_support::server,
    };
    fn fixture(dir: &Path, generation: bool) -> ImageTools {
        let store = Store::open(dir.join("state")).unwrap();
        let session = Session::new(dir.into(), &AppSettings::default());
        let id = session.id.clone();
        ImageTools::new(
            store.clone(),
            Auth::new(store).unwrap(),
            dir.into(),
            &id,
            generation,
            Arc::new(move || Ok(session.clone())),
            ImageTools::client().unwrap(),
        )
    }
    fn response(bytes: &[u8]) -> String {
        json!({"created":123,"data":[{"b64_json":STANDARD.encode(bytes)}]}).to_string()
    }
    fn api(tools: &ImageTools) {
        tools.store.save_api_key("test-api-secret").unwrap();
        let mut c = Catalog::default();
        c.settings.images.backend = Backend::Api;
        c.settings.images.model = "custom-image-model".into();
        c.settings.images.quality = "max".into();
        tools.store.save_catalog(&c).unwrap();
    }
    #[tokio::test]
    async fn api_generation_and_gif_edit_use_explicit_billing_and_settings() {
        let dir = tempfile::tempdir().unwrap();
        let mut tools = fixture(dir.path(), true);
        let checkout = tools.store.root().join("worktrees/repo/feature");
        let assets = tools.store.root().join("media-assets");
        fs::create_dir_all(&checkout).unwrap();
        fs::create_dir(&assets).unwrap();
        tools.workspace = checkout.clone();
        api(&tools);
        let (url, mut requests, task) =
            server(vec![(200, response(&png())), (200, response(&gif()))]).await;
        tools.api_endpoint = url;
        let result = tools
            .call(
                "image_gen__imagegen",
                r#"{"prompt":"small icon","output_path":"icon.png"}"#,
                "req1",
                &CancellationToken::new(),
            )
            .await
            .unwrap();
        assert_eq!(fs::read(checkout.join("icon.png")).unwrap(), png());
        assert!(!result.text.contains("base64"));
        assert!(
            result.value["image_url"]
                .as_str()
                .unwrap()
                .starts_with("data:image/png;base64,")
        );
        let request = requests.recv().await.unwrap();
        assert!(request.starts_with("POST /generations"));
        assert!(request.contains("Bearer test-api-secret"));
        assert!(!request.contains("chatgpt-account-id"));
        let body: Value = serde_json::from_str(request.split_once("\r\n\r\n").unwrap().1).unwrap();
        assert_eq!(body["model"], "custom-image-model");
        assert_eq!(body["quality"], "max");
        assert_eq!(body["output_format"], "png");
        tools.call("image_gen__imagegen",&json!({"prompt":"animate it","output_path":assets.join("icon.gif"),"referenced_image_paths":[checkout.join("icon.png")],"gif":{"frame_count":2,"frame_duration_ms":230},"transparent_background":true}).to_string(),"req2",&CancellationToken::new()).await.unwrap();
        assert_eq!(fs::read(assets.join("icon.gif")).unwrap(), gif());
        let request = requests.recv().await.unwrap();
        assert!(request.starts_with("POST /edits"));
        let body: Value = serde_json::from_str(request.split_once("\r\n\r\n").unwrap().1).unwrap();
        assert_eq!(body["frame_count"], 2);
        assert_eq!(body["frame_duration_ms"], 230);
        assert_eq!(body["background"], "transparent");
        assert!(
            body["images"][0]["image_url"]
                .as_str()
                .unwrap()
                .starts_with("data:image/png;base64,")
        );
        task.await.unwrap();
    }
    #[tokio::test]
    async fn recent_image_edit_includes_results_from_the_still_streaming_response() {
        let dir = tempfile::tempdir().unwrap();
        let mut tools = fixture(dir.path(), true);
        api(&tools);
        let mut session = (tools.history)().unwrap();
        let older = tools.media.image(&gif()).unwrap();
        let latest = tools.media.image(&png()).unwrap();
        session
            .input
            .push(json!({"type":"custom_tool_call_output", "call_id":"old",
            "output":[{"type":"radar_media","media":older}]}));
        let mut progress = crate::store::InProgressResponse::default();
        progress.results.insert(
            0,
            json!({"type":"custom_tool_call_output", "call_id":"early",
            "output":[{"type":"radar_media","media":latest}]}),
        );
        session.in_progress_response = Some(progress);
        tools.history = Arc::new(move || Ok(session.clone()));
        let (url, mut requests, server) = server(vec![(200, response(&png()))]).await;
        tools.api_endpoint = url;
        tools.call("image_gen__imagegen",
            r#"{"prompt":"edit the image just returned","output_path":"edited.png","num_last_images_to_include":1}"#,
            "edit", &CancellationToken::new()).await.unwrap();
        let request = requests.recv().await.unwrap();
        assert!(request.starts_with("POST /edits"));
        let body: Value = serde_json::from_str(request.split_once("\r\n\r\n").unwrap().1).unwrap();
        assert_eq!(body["images"].as_array().unwrap().len(), 1);
        assert_eq!(
            media::parse_data_url(body["images"][0]["image_url"].as_str().unwrap())
                .unwrap()
                .1,
            png()
        );
        server.await.unwrap();
    }
    #[tokio::test]
    async fn codex_uses_oauth_and_never_api_key_and_http_failure_is_not_replayed() {
        let dir = tempfile::tempdir().unwrap();
        let mut tools = fixture(dir.path(), true);
        tools
            .store
            .save_api_key("must-not-use-this-api-key")
            .unwrap();
        tools
            .store
            .write(
                "auth.json",
                &crate::auth::Credentials {
                    access_token: "subscription-token".into(),
                    refresh_token: "refresh".into(),
                    expires_at: crate::store::now() + 3600,
                    account_id: Some("account-id".into()),
                    email: None,
                },
            )
            .unwrap();
        tools.auth = Auth::new(tools.store.clone()).unwrap();
        let (url, mut requests, task) = server([
            (
                503,
                "<html>Proxy error: subscription-token unavailable</html>".into(),
            ),
            (200, response(&png())),
        ])
        .await;
        tools.codex_endpoint = format!("{url}/codex");
        tools.api_endpoint = format!("{url}/api");
        let error = tools
            .call(
                "image_gen__imagegen",
                r#"{"prompt":"icon","output_path":"icon.png"}"#,
                "r",
                &CancellationToken::new(),
            )
            .await
            .err()
            .unwrap()
            .to_string();
        assert!(error.contains("503"));
        assert!(!error.contains("subscription-token"));
        let request = requests.recv().await.unwrap();
        assert!(request.contains("Bearer subscription-token"));
        assert_eq!(
            crate::test_support::header(&request, "chatgpt-account-id"),
            Some("account-id")
        );
        assert!(!request.contains("must-not-use"));
        assert!(matches!(
            requests.try_recv(),
            Err(tokio::sync::mpsc::error::TryRecvError::Empty)
        ));
        task.abort();
        assert!(!dir.path().join("icon.png").exists());
    }
    #[tokio::test]
    async fn validation_rejects_mistakes_before_network_and_preserves_wrong_format_result() {
        let dir = tempfile::tempdir().unwrap();
        let mut tools = fixture(dir.path(), true);
        api(&tools);
        let (url, mut requests, task) = server(vec![(200, response(&png()))]).await;
        tools.api_endpoint = url.clone();
        tools.codex_endpoint = url;
        let media = tools.store.root().join("media/session");
        let notes = tools.store.root().join("note-images");
        let alias = dir.path().join("linked-media");
        fs::create_dir_all(&media).unwrap();
        fs::create_dir_all(&notes).unwrap();
        std::os::unix::fs::symlink(&media, &alias).unwrap();
        for args in [
            json!({"prompt":"x","output_path":media.join("icon.png")}),
            json!({"prompt":"x","output_path":notes.join("icon.png")}),
            json!({"prompt":"x","output_path":alias.join("icon.png")}),
            json!({"prompt":"x","output_path":"bad.png","gif":{}}),
            json!({"prompt":"x","output_path":"x.gif","gif":{"frame_count":17}}),
            json!({"prompt":"x","output_path":"x.png","num_last_images_to_include":0}),
        ] {
            assert!(
                tools
                    .call(
                        "image_gen__imagegen",
                        &args.to_string(),
                        "r",
                        &CancellationToken::new(),
                    )
                    .await
                    .is_err(),
                "{args}"
            );
        }
        assert!(
            matches!(
                requests.try_recv(),
                Err(tokio::sync::mpsc::error::TryRecvError::Empty)
            ),
            "invalid requests must not reach the backend"
        );
        let error = tools
            .call(
                "image_gen__imagegen",
                r#"{"prompt":"x","output_path":"animation.gif","gif":{}}"#,
                "r",
                &CancellationToken::new(),
            )
            .await
            .err()
            .unwrap()
            .to_string();
        assert_eq!(crate::test_support::saved_output(&error), png());
        assert!(!dir.path().join("animation.gif").exists());
        task.await.unwrap();
    }
    #[tokio::test]
    async fn malformed_generation_responses_remain_recoverable_without_regenerating() {
        let dir = tempfile::tempdir().unwrap();
        let mut tools = fixture(dir.path(), true);
        api(&tools);
        let responses = [
            "{broken test-api-secret",
            r#"{"data":["unexpected"]}"#,
            r#"{"data":[{"b64_json":"!bad"}]}"#,
            r#"{"data":[{"b64_json":""}],"error":{"message":"generation failed"}}"#,
            r#"{"data":[{"b64_json":"iVBORw0KGgo="}],"diagnostic":"truncated PNG"}"#,
        ];
        let (url, mut requests, task) =
            server(responses.into_iter().map(|body| (200, body.to_owned()))).await;
        tools.api_endpoint = url;
        for body in responses {
            let error = tools
                .call(
                    "image_gen__imagegen",
                    r#"{"prompt":"x","output_path":"icon.png"}"#,
                    "r",
                    &CancellationToken::new(),
                )
                .await
                .err()
                .unwrap();
            let notice = error.to_string();
            assert!(!notice.contains("test-api-secret"));
            assert_eq!(
                crate::test_support::saved_output(&notice),
                body.replace("test-api-secret", "[redacted]").as_bytes()
            );
            requests.try_recv().unwrap();
            assert!(requests.try_recv().is_err());
        }
        task.await.unwrap();
        assert!(!dir.path().join("icon.png").exists());
    }

    async fn gated_server() -> (
        String,
        tokio::sync::oneshot::Receiver<()>,
        tokio::sync::oneshot::Sender<String>,
        tokio::task::JoinHandle<()>,
    ) {
        use tokio::io::AsyncWriteExt;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let (accepted, arrival) = tokio::sync::oneshot::channel();
        let (reply, response) = tokio::sync::oneshot::channel::<String>();
        let task = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            crate::test_support::read_request(&mut socket).await;
            accepted.send(()).unwrap();
            if let Ok(body) = response.await {
                let _=socket.write_all(format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len()).as_bytes()).await;
            }
        });
        (url, arrival, reply, task)
    }
    #[tokio::test]
    async fn dispatched_cancellation_is_uncertain_and_publication_failure_keeps_paid_result() {
        let dir = tempfile::tempdir().unwrap();
        let mut tools = fixture(dir.path(), true);
        api(&tools);
        let (url, arrival, reply, server) = gated_server().await;
        tools.api_endpoint = url;
        let tools = Arc::new(tools);
        let cancel = CancellationToken::new();
        let token = cancel.clone();
        let worker = tools.clone();
        let call = tokio::spawn(async move {
            worker
                .call(
                    "image_gen__imagegen",
                    r#"{"prompt":"x","output_path":"cancelled.png"}"#,
                    "r",
                    &token,
                )
                .await
        });
        arrival.await.unwrap();
        cancel.cancel();
        assert!(call.await.unwrap().is_err());
        assert!(!dir.path().join("cancelled.png").exists());
        drop(reply);
        server.await.unwrap();
        drop(tools);
        let mut tools = fixture(dir.path(), true);
        api(&tools);
        let (url, arrival, reply, server) = gated_server().await;
        tools.api_endpoint = url;
        let tools = Arc::new(tools);
        let worker = tools.clone();
        let call = tokio::spawn(async move {
            worker
                .call(
                    "image_gen__imagegen",
                    r#"{"prompt":"x","output_path":"race.png"}"#,
                    "r",
                    &CancellationToken::new(),
                )
                .await
        });
        arrival.await.unwrap();
        fs::write(dir.path().join("race.png"), b"competitor").unwrap();
        reply.send(response(&png())).unwrap();
        let error = format!("{:#}", call.await.unwrap().err().unwrap());
        assert_eq!(
            fs::read(dir.path().join("race.png")).unwrap(),
            b"competitor"
        );
        assert_eq!(crate::test_support::saved_output(&error), png());
        server.await.unwrap();
    }
}
