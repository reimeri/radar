use crate::{
    auth::apps::Apps,
    image_tools::Destination,
    media::{Media, MediaStore},
};
use anyhow::{Context, Result, bail, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::{Value, json};
use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

const LOOKUP: &str = "sound.get_audio_result";
const CONNECTOR: &str = "connector_openai_audiogen";

pub(crate) struct Sound {
    pub apps: Apps,
    pub media: Arc<MediaStore>,
    pub workspace: PathBuf,
    pub root: PathBuf,
}

impl Sound {
    pub async fn call(
        &self,
        name: &str,
        args: &str,
        cancel: &CancellationToken,
        request: &str,
        observer: &crate::code_mode::Observer,
    ) -> Result<(Value, Option<Media>)> {
        let mut args: Value = serde_json::from_str(args)?;
        if !matches!(name, "sound__generate_audio" | "sound__get_audio_result") {
            let tool = name.replacen("sound__", "sound.", 1);
            return tokio::select! {
                _=cancel.cancelled()=>bail!("Sound cancelled; check the library before repeating a voice save"),
                result=async{
                    self.apps.connect(CONNECTOR, &tool).await?;
                    let result = self.apps.call(&tool, &args).await.context(
                        "Sound lookup or save failed; check the library before repeating a voice save",
                    )?;
                    self.library_result(result).await
                }=>result
            };
        }
        let fields = args.as_object_mut().context("Expected Sound arguments")?;
        let path = self.workspace.join(
            fields
                .remove("output_path")
                .as_ref()
                .and_then(Value::as_str)
                .context("Supply a new .wav output_path")?,
        );
        ensure!(
            path.extension().is_some_and(|ext| ext == "wav"),
            "output_path must end in .wav"
        );
        let output = Destination::new(&path, &self.root)?;
        let mp3 = fields
            .remove("mp3")
            .map(serde_json::from_value::<bool>)
            .transpose()?
            .unwrap_or(true);
        let mut task = None;
        let tool = if name == "sound__get_audio_result" {
            task = Some(
                args["task_id"]
                    .as_str()
                    .context("Missing Sound task ID")?
                    .to_owned(),
            );
            LOOKUP
        } else {
            generation_tool(&args)?
        };
        let work = async {
            self.apps.connect(CONNECTOR, tool).await?;
            if tool == "sound.extend_audio"
                && let Some(state) = args.get_mut("source_state")
            {
                let path = Path::new(
                    state
                        .as_str()
                        .context("Expected a Sound continuation path")?,
                );
                ensure!(
                    path.parent().and_then(Path::parent) == Some(self.root.join("media").as_path())
                        && path.extension().is_some_and(|ext| ext == "dat"),
                    "Use the private source_state returned by Sound"
                );
                let bytes = tokio::fs::read(path)
                    .await
                    .context("Continuation missing. Recover the original task first")?;
                *state = self.apps.upload("continuation.dat", bytes).await?;
            }
            let started = Instant::now();
            let result = self
                .apps
                .call(tool, &args)
                .await
                .context("Sound outcome unknown. Check Sound history, do not resubmit")?;
            if task.is_none() {
                task = task_id(&result);
                if let Some(task_id) = task.clone() {
                    let observer = observer.clone();
                    let id = request.to_owned();
                    tokio::task::spawn_blocking(move || {
                        observer(crate::code_mode::Event::SoundTask { id, task_id })
                    })
                    .await??;
                }
            }
            let result = self
                .complete(result, tool, args, task.as_deref(), started)
                .await?;
            self.save(result, output, task.as_deref(), cancel).await
        };
        let result = tokio::select! {
            biased;
            _=cancel.cancelled()=>Err(anyhow::anyhow!("Sound cancelled; remote work may still complete. Check {}",path.display())),
            result=work=>result
        };
        let (mut value,recording)=match task {
            Some(id)=>result.with_context(||format!("Recover the existing clip with sound__get_audio_result using task_id {id}. Do not regenerate")),
            None=>result,
        }?;
        if mp3 {
            let export = tokio::select! {
                _=cancel.cancelled()=>Err(anyhow::anyhow!("Export cancelled")),
                result=export_mp3(&path)=>result,
            };
            match export {
                Ok(path) => value["mp3_path"] = json!(path),
                Err(error) => notice(&mut value, format!("WAV saved; MP3 unavailable: {error:#}")),
            }
        }
        Ok((value, Some(recording)))
    }

    async fn lookup(&self, id: &str) -> Result<Value> {
        self.apps
            .call(LOOKUP, &json!({"task_id":id}))
            .await
            .context("Could not check the existing Sound task")
    }

    async fn complete(
        &self,
        mut result: Value,
        tool: &str,
        mut args: Value,
        task: Option<&str>,
        started: Instant,
    ) -> Result<Value> {
        let mut checked_unknown = false;
        loop {
            let text = message(&result);
            let info = details(&result, &text);
            match info["status"].as_str() {
                Some("unconfirmed")
                    if tool != LOOKUP
                        && args.get("retry_task_id").is_none()
                        && started.elapsed() < Duration::from_secs(600) =>
                {
                    args["retry_task_id"] = json!(task.context("Missing Sound task ID")?);
                    result = self.apps.call(tool, &args).await?;
                    continue;
                }
                Some("pending") => {
                    let wait = Duration::from_secs(
                        info["retry_after_seconds"].as_u64().unwrap_or(10).max(1),
                    );
                    ensure!(
                        started.elapsed().saturating_add(wait) <= Duration::from_secs(960),
                        "Sound is still pending"
                    );
                    tokio::time::sleep(wait).await;
                }
                Some("unknown") if !checked_unknown => checked_unknown = true,
                Some("unconfirmed" | "failed" | "unknown" | "blocked" | "moderation_blocked") => {
                    bail!("Sound did not complete: {text}")
                }
                _ => {
                    ensure!(
                        result["isError"] != true,
                        "Sound rejected this task: {text}"
                    );
                    return Ok(result);
                }
            }
            result = self.lookup(task.context("Missing Sound task ID")?).await?;
        }
    }

    async fn save(
        &self,
        mut result: Value,
        output: Destination,
        task: Option<&str>,
        cancel: &CancellationToken,
    ) -> Result<(Value, Media)> {
        let mut value = json!({"path":output.path});
        if let Some(id) = task {
            value["task_id"] = json!(id);
        }
        let mut audio = None;
        let mut state = None;
        for attempt in 0..=1 {
            for link in blocks(&result).filter(|b| b["type"] == "resource_link") {
                let (target, extension) = match link["mimeType"].as_str() {
                    Some("audio/wav") if audio.is_none() => (&mut audio, "wav"),
                    Some("application/octet-stream") if state.is_none() => (&mut state, "dat"),
                    _ => continue,
                };
                match self.apps.download(link).await {
                    Ok(bytes) => {
                        let media = self.media.clone();
                        *target = Some(
                            tokio::task::spawn_blocking(move || media.save(&bytes, extension))
                                .await??,
                        );
                    }
                    Err(e) => notice(&mut value, format!("{extension}: {e:#}")),
                }
            }
            if attempt == 1 || audio.is_some() && state.is_some() {
                break;
            }
            let Some(id) = task else {
                break;
            };
            match self.lookup(id).await {
                Ok(recovered) if recovered["isError"] != true => result = recovered,
                Ok(_) => break,
                Err(error) => {
                    notice(&mut value, format!("File recovery failed: {error:#}"));
                    break;
                }
            }
        }
        let path = audio
            .with_context(|| format!("No complete WAV downloaded. {value} State: {state:?}"))?;
        if let Some(state) = state {
            value["source_state"] = json!(state);
        } else {
            notice(
                &mut value,
                "Continuation missing; recover this task to extend it.".into(),
            );
        }
        for line in message(&result)
            .lines()
            .filter(|l| !l.starts_with("Task ID: "))
        {
            notice(&mut value, line.into());
        }
        let saved = path.clone();
        let media = self.media.clone();
        let cancel = cancel.clone();
        let recording = tokio::task::spawn_blocking(move || -> Result<_> {
            let bytes = std::fs::read(&saved)?;
            hound::WavReader::new(bytes.as_slice()).context("Sound returned invalid WAV")?;
            media.while_live(|| {
                ensure!(!cancel.is_cancelled(), "Sound publication cancelled");
                output.publish(&bytes)
            })?;
            Ok(Media::audio(saved, "audio/wav".into(), bytes.len()))
        })
        .await?
        .with_context(|| format!("WAV preserved at {}", path.display()))?;
        Ok((value, recording))
    }

    async fn library_result(&self, result: Value) -> Result<(Value, Option<Media>)> {
        let text = message(&result);
        ensure!(result["isError"] != true, "Sound: {text}");
        let mut value = details(&result, &text);
        let mut preview = None;
        for block in blocks(&result) {
            let bytes = match block["type"].as_str() {
                Some("audio") => {
                    STANDARD.decode(block["data"].as_str().context("Missing preview audio")?)?
                }
                Some("resource_link") if block["mimeType"] == "audio/wav" => {
                    self.apps.download(block).await?
                }
                _ => continue,
            };
            let media = self.media.clone();
            let clip = tokio::task::spawn_blocking(move || media.audio(&bytes, None)).await??;
            value["preview_path"] = json!(clip.path);
            preview = Some(clip);
        }
        Ok((value, preview))
    }
}

fn generation_tool(args: &Value) -> Result<&'static str> {
    let seconds = args["seconds"].as_f64().context("Missing duration")?;
    ensure!(
        (0.1..=180.).contains(&seconds) && (seconds * 10.).fract() == 0.,
        "Use 0.1 to 180 seconds in tenths"
    );
    ensure!(
        args["caption"]["description"]
            .as_str()
            .is_some_and(|d| !d.trim().is_empty()),
        "Missing caption.description"
    );
    ensure!(
        args.get("retry_task_id").is_none(),
        "Only Sound can authorize resuming a task"
    );
    match (args.get("source_state"), args.get("voice_id")) {
        (Some(_), Some(_)) => bail!("Choose a continuation or a voice, not both"),
        (None, None) => Ok("sound.generate_audio"),
        _ => Ok("sound.extend_audio"),
    }
}

fn blocks(result: &Value) -> impl Iterator<Item = &Value> {
    result["content"].as_array().into_iter().flatten()
}

fn notice(value: &mut Value, message: String) {
    if let Some(previous) = value["notice"].as_str() {
        value["notice"] = json!(format!("{previous}\n{message}"));
    } else {
        value["notice"] = json!(message);
    }
}

fn task_id(result: &Value) -> Option<String> {
    let text = message(result);
    let info = details(result, &text);
    info["task_id"]
        .as_str()
        .or_else(|| {
            text.lines()
                .find_map(|line| line.strip_prefix("Task ID: ").map(str::trim))
        })
        .map(str::to_owned)
}

fn message(result: &Value) -> String {
    blocks(result)
        .filter_map(|b| b["text"].as_str())
        .map(|text| {
            if text.contains(".oaiusercontent.com/") {
                "[private Sound file link]"
            } else {
                text
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn details(result: &Value, text: &str) -> Value {
    let mut value = if result["structuredContent"]
        .as_object()
        .is_some_and(|m| !m.is_empty())
    {
        result["structuredContent"].clone()
    } else {
        match serde_json::from_str::<Value>(text) {
            Ok(value) if value.is_object() => value,
            _ => json!({"text":text}),
        }
    };
    strip_links(&mut value);
    value
}

fn strip_links(value: &mut Value) {
    match value {
        Value::Array(items) => items.iter_mut().for_each(strip_links),
        Value::Object(fields) => {
            fields.remove("_meta");
            fields.remove("download_url");
            fields.values_mut().for_each(strip_links)
        }
        Value::String(s) if s.contains(".oaiusercontent.com/") => *value = Value::Null,
        _ => {}
    }
}

async fn export_mp3(wav: &Path) -> Result<PathBuf> {
    let mp3 = wav.with_extension("mp3");
    let temp = tempfile::NamedTempFile::new_in(wav.parent().expect("WAV destination"))?;
    let status = tokio::process::Command::new(crate::recording::executable("ffmpeg"))
        .args(["-nostdin", "-v", "error", "-y", "-i"])
        .arg(wav)
        .args(["-codec:a", "libmp3lame", "-q:a", "2", "-f", "mp3"])
        .arg(temp.path())
        .kill_on_drop(true)
        .status()
        .await
        .context("Install FFmpeg for MP3 export")?;
    ensure!(status.success(), "FFmpeg could not encode the recording");
    temp.persist_noclobber(&mp3).with_context(|| {
        format!(
            "Could not create {}. Existing files are not overwritten.",
            mp3.display()
        )
    })?;
    Ok(mp3)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        auth::Auth,
        code_mode::{Event, Observer},
        test_support::{authenticated_store, header, read_request},
    };
    use tokio::{io::AsyncWriteExt, net::TcpListener};

    #[tokio::test]
    async fn sound_recovers_the_original_task_and_delivers_wav_even_if_state_is_unavailable()
    -> Result<()> {
        let wav = include_bytes!("../tests/fixtures/tone.wav");
        for missing in [false, true] {
            let dir = tempfile::tempdir()?;
            let root = dir.path().join("state");
            let listener = TcpListener::bind("127.0.0.1:0").await?;
            let base = format!("http://{}", listener.local_addr()?);
            let sound = Sound {
                apps: Apps {
                    auth: Auth::new(authenticated_store(root.clone()))?,
                    base: base.clone(),
                },
                media: Arc::new(MediaStore::new(root.join("media/session"))),
                workspace: dir.path().into(),
                root,
            };
            let url = format!("{base}/wav?signature=private");
            let mut content = vec![
                json!({"type":"text","text":"Task ID: audiogen_take"}),
                json!({"type":"resource_link","mimeType":"audio/wav","size":wav.len(),"_meta":{"openai/downloadUrl":url}}),
            ];
            if !missing {
                content.push(json!({"type":"resource_link","mimeType":"application/octet-stream","size":5,"_meta":{"openai/downloadUrl":format!("{base}/state")}}));
            }
            let mut replies = vec![
                json!({"protocolVersion":"2025-06-18"}),
                Value::Null,
                json!({"tools":[{"name":"sound.generate_audio","_meta":{"connector_id":"connector_openai_audiogen"}}]}),
            ];
            if missing {
                replies.push(
                    json!({"structuredContent":{"status":"unknown","task_id":"audiogen_take"}}),
                );
            }
            replies.push(json!({"content":content,"isError":false}));
            let (received, mut downloads) = tokio::sync::mpsc::unbounded_channel();
            let server = tokio::spawn(async move {
                let mut requests = Vec::new();
                for result in replies {
                    let (mut socket, _) = listener.accept().await.unwrap();
                    let request = read_request(&mut socket).await;
                    assert_eq!(
                        header(&request, "authorization"),
                        Some("Bearer fixture-access")
                    );
                    let body: Value =
                        serde_json::from_str(request.split_once("\r\n\r\n").unwrap().1).unwrap();
                    let reply =
                        json!({"jsonrpc":"2.0","id":body["id"],"result":result}).to_string();
                    requests.push(body);
                    socket.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nConnection: close\r\n\r\n{reply}").as_bytes()).await.unwrap();
                }
                for bytes in [wav.as_slice(), b"state"] {
                    let (mut socket, _) = listener.accept().await.unwrap();
                    let request = read_request(&mut socket).await;
                    let is_download = request.starts_with("GET ");
                    received.send(is_download).unwrap();
                    if is_download {
                        assert!(header(&request, "authorization").is_none());
                        socket
                            .write_all(b"HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n")
                            .await
                            .unwrap();
                        socket.write_all(bytes).await.unwrap();
                    } else {
                        assert!(missing);
                        let call: Value =
                            serde_json::from_str(request.split_once("\r\n\r\n").unwrap().1)
                                .unwrap();
                        assert_eq!(call["params"]["name"], "sound.get_audio_result");
                        socket
                            .write_all(b"HTTP/1.1 503 Busy\r\nConnection: close\r\n\r\n")
                            .await
                            .unwrap();
                    }
                }
                requests
            });
            let (send, mut receive) = tokio::sync::mpsc::unbounded_channel();
            let observer: Observer = Arc::new(move |event| {
                send.send(event).unwrap();
                Ok(())
            });
            let (result,media)=sound.call("sound__generate_audio",r#"{"caption":{"description":"click"},"seconds":1.2,"output_path":"cue.wav","mp3":false}"#,&CancellationToken::new(),"request",&observer).await?;
            assert!(downloads.try_recv()?);
            assert_eq!(downloads.try_recv()?, !missing);
            let requests = server.await?;
            assert_eq!(
                requests[3]["params"],
                json!({"name":"sound.generate_audio","arguments":{"seconds":1.2,"caption":{"description":"click"}}})
            );
            if missing {
                assert_eq!(
                    requests[4]["params"],
                    json!({"name":"sound.get_audio_result","arguments":{"task_id":"audiogen_take"}})
                );
            }
            assert_eq!(result["task_id"], "audiogen_take");
            assert!(
                matches!(receive.try_recv()?,Event::SoundTask{id,task_id} if id=="request" && task_id=="audiogen_take")
            );
            assert!(!result.to_string().contains("signature"));
            assert_eq!(std::fs::read(dir.path().join("cue.wav"))?, wav);
            assert_eq!(std::fs::read(media.unwrap().path)?, wav);
            if missing {
                assert!(result.get("source_state").is_none());
                assert!(result.get("notice").is_some());
            } else {
                assert_eq!(
                    std::fs::read(result["source_state"].as_str().unwrap())?,
                    b"state"
                );
            }
        }
        Ok(())
    }
}
