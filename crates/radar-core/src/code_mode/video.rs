use super::{AppTools, catalog::Tool};
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use std::os::unix::fs::FileExt;
use tokio_util::sync::CancellationToken;

const CONNECTOR: &str = "connector_openai_video_tool";

pub(super) fn tools() -> [Tool; 2] {
    [
        Tool {
            name: "video_understanding__get_metadata",
            description: "Upload one local MP4 or WebM to OpenAI for analysis. Use the attachment snapshot path if provided. Call once and reuse source_ref for every video_view window and page; upload again if the reference expires.".into(),
            input_schema: json!({"type":"object","properties":{
                "path":{"type":"string","description":"Absolute or workspace-relative video path."}
            },"required":["path"],"additionalProperties":false}),
            output_schema: json!({"type":"object","properties":{
                "source_ref":{"type":"string"},"duration_seconds":{"type":"number"},
                "width":{"type":"integer"},"height":{"type":"integer"},
                "source_fps":{"type":"number"},"has_audio":{"type":"boolean"}
            }}),
        },
        Tool {
            name: "video_understanding__video_view",
            description: "Emit with content(await tools.video_understanding__video_view({...})). Start with sparse frames; revisit brief windows at higher fps or resolution. Keep each cell below 64 media items. The first text block contains JSON with next_cursor; if present, pass it as cursor with unchanged settings for the next page.".into(),
            input_schema: json!({"type":"object","properties":{
                "source_ref":{"type":"string","description":"Exact source_ref from get_metadata."},
                "start":{"type":"number","minimum":0,"default":0,"description":"Inclusive seconds."},
                "end":{"type":"number","exclusiveMinimum":0,"description":"Exclusive seconds, up to 10800 seconds after start."},
                "fps":{"type":"number","exclusiveMinimum":0,"maximum":60,"default":1},
                "resolution":{"description":"Maximum short side in pixels (default 360) or exact dimensions.","anyOf":[
                    {"type":"integer","minimum":16,"maximum":2048},
                    {"type":"object","properties":{"width":{"type":"integer","minimum":16,"maximum":2048},"height":{"type":"integer","minimum":16,"maximum":2048}},"required":["width","height"],"additionalProperties":false}
                ]},
                "modalities":{"type":"array","items":{"enum":["frames","audio"]},"uniqueItems":true,"description":"Use [] for metadata only."},
                "cursor":{"type":"string"}
            },"required":["source_ref"],"additionalProperties":false}),
            output_schema: json!({"type":"array","items":{"type":"object"},"description":"Ordered MCP text, image and audio blocks."}),
        },
    ]
}

fn open_video(path: &std::path::Path) -> Result<(tokio::fs::File, &'static str, &'static str)> {
    let file = crate::open_regular(path)
        .with_context(|| format!("Cannot open video {}", path.display()))?;
    let probe = crate::recording::probe(path)?;
    ensure!(probe.video, "The file has no video stream");
    let brand = probe.format["tags"]["major_brand"].as_str();
    let (name, mime) = match probe.format["format_name"].as_str() {
        Some("mov,mp4,m4a,3gp,3g2,mj2")
            if brand.is_some_and(|b| {
                b.starts_with("iso") || matches!(b, "mp41" | "mp42" | "avc1" | "dash" | "M4V ")
            }) =>
        {
            ("video.mp4", "video/mp4")
        }
        Some("matroska,webm") => {
            let mut header = [0; 256];
            let len = file.read_at(&mut header, 0)?;
            ensure!(
                header[..len].windows(7).any(|w| w == b"\x42\x82\x84webm"),
                "Expected WebM, not Matroska. Convert the video and retry."
            );
            ("video.webm", "video/webm")
        }
        _ => bail!("Expected an MP4 or WebM file; convert the video and retry"),
    };
    Ok((tokio::fs::File::from_std(file), name, mime))
}

impl AppTools {
    pub(super) async fn video(
        &self,
        name: &str,
        args: &str,
        cancel: &CancellationToken,
    ) -> Result<(Value, String)> {
        let tool = name.replacen("video_understanding__", "video_understanding.", 1);
        let metadata = tool == "video_understanding.get_metadata";
        let mut args: Value = serde_json::from_str(args)?;
        let work = async {
            self.apps.connect(CONNECTOR, &tool).await?;
            if metadata {
                let path = self
                    .workspace
                    .join(args["path"].as_str().context("Expected video path")?);
                let (file, name, mime) =
                    tokio::task::spawn_blocking(move || open_video(&path)).await??;
                args = json!({"path":self.apps.upload(name, mime, file).await?});
            }
            self.apps.call(&tool, &args).await
        };
        let mut result = tokio::select! {
            _ = cancel.cancelled() => bail!("Video analysis cancelled; the file may already have uploaded"),
            result = work => result?,
        };
        let blocks = result["content"]
            .as_array()
            .context("Missing video content")?;
        let summary = blocks
            .iter()
            .filter_map(|b| b["text"].as_str())
            .collect::<Vec<_>>()
            .join("\n");
        ensure!(result["isError"] != true, "Video Understanding: {summary}");
        let value = if metadata {
            let info = result["structuredContent"].take();
            ensure!(
                info["source_ref"].is_string(),
                "Missing video reference: {summary}"
            );
            info
        } else {
            result["content"].take()
        };
        Ok((value, summary))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        auth::{Auth, apps::Apps},
        code_mode::{CodeMode, Event},
        image_tools::ImageTools,
        media::Part,
        shell::Shell,
        store::{Session, Settings},
        test_support::{authenticated_store, read_request_bytes, server},
    };
    use base64::{Engine, engine::general_purpose::STANDARD};
    use std::sync::Arc;
    use tokio::{io::AsyncWriteExt, net::TcpListener};

    #[tokio::test]
    async fn video_snapshot_upload_and_window_return_ordered_media() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dir.path().join("state");
        let store = authenticated_store(root.clone());
        let auth = Auth::new(store.clone())?;
        let mut session = Session::new(dir.path().into(), &Settings::default());
        session.model = crate::models::ASTRA.id.into();
        let schema = crate::code_mode::tools(false, dir.path(), &session.model);
        let description = schema[0]["description"].as_str().unwrap();
        assert!(description.contains("video_understanding__"));
        assert!(!description.contains("video_understanding__video_view"));
        let snapshot = include_bytes!("../../tests/fixtures/tone-video.webm");
        std::fs::write(dir.path().join("snapshot"), snapshot)?;
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let upload = format!("http://{}", listener.local_addr()?);
        let put = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let request = read_request_bytes(&mut socket).await;
            socket
                .write_all(b"HTTP/1.1 201 Created\r\nContent-Length: 0\r\n\r\n")
                .await
                .unwrap();
            request
        });
        let rpc = |result: Value| (200, json!({"id":1,"result":result}).to_string());
        let catalog = rpc(json!({"tools":[
            {"name":"video_understanding.get_metadata","_meta":{"connector_id":"connector_openai_video_tool"}},
            {"name":"video_understanding.video_view","_meta":{"connector_id":"connector_openai_video_tool"}}
        ]}));
        let png = crate::media::tests::png();
        let encoded = STANDARD.encode(&png);
        let wav = include_bytes!("../../tests/fixtures/tone.wav");
        let (base, mut requests, _) = server([
            rpc(json!({})), (204, String::new()), catalog.clone(),
            (200, json!({"file_id":"file_test","upload_url":upload}).to_string()),
            (200, json!({"status":"success","download_url":"https://example.com/private"}).to_string()),
            rpc(json!({"content":[{"type":"text","text":"metadata"}],"structuredContent":{"source_ref":"sediment://file_test"}})),
            rpc(json!({})), (204, String::new()), catalog,
            rpc(json!({"content":[
                {"type":"text","text":r#"{"next_cursor":"page-two"}"#},
                {"type":"text","text":"Frame at 1.5"},
                {"type":"image","mimeType":"image/png","data":encoded},
                {"type":"text","text":"Audio at 1.5"},
                {"type":"audio","mimeType":"audio/wav","data":STANDARD.encode(wav)}
            ]})),
        ]).await;
        let images = Arc::new(ImageTools::new(
            store,
            auth.clone(),
            dir.path().into(),
            &session.id.clone(),
            true,
            Arc::new(move || Ok(session.clone())),
            ImageTools::client()?,
        ));
        let mode = CodeMode::new(
            Arc::new(Shell::new(dir.path().into())),
            Arc::new(move |event| {
                if let Event::Tool(t) = event
                    && let Some(output) = t.output
                {
                    assert!(!output.contains("example.com/private") && !output.contains(&encoded));
                }
                Ok(())
            }),
        )
        .with_apps(Some(Arc::new(AppTools {
            apps: Apps { auth, base },
            media: images.media.clone(),
            workspace: dir.path().into(),
            root,
        })))
        .with_images(images);
        let output = tokio::task::spawn_blocking(move || mode.exec_output(
            r#"const {source_ref} = await tools.video_understanding__get_metadata({path:"snapshot"});
            content(await tools.video_understanding__video_view({source_ref,start:1.5,end:2,fps:4,modalities:["frames","audio"]}));"#,
            "video", &CancellationToken::new(),
        )).await??;
        assert!(!output.failed, "{}", output.summary());
        assert!(put.await?.ends_with(snapshot));
        let calls: Vec<Value> = std::iter::from_fn(|| requests.try_recv().ok())
            .map(|r| serde_json::from_str::<Value>(r.split_once("\r\n\r\n").unwrap().1).unwrap())
            .filter(|r| r["method"] == "tools/call")
            .collect();
        assert_eq!(
            calls[0]["params"]["arguments"]["path"]["mime_type"],
            "video/webm"
        );
        assert_eq!(
            calls[1]["params"],
            json!({"name":"video_understanding.video_view","arguments":{
                "source_ref":"sediment://file_test","start":1.5,"end":2,"fps":4,"modalities":["frames","audio"]
            }})
        );
        let [
            ..,
            Part::InputText { text: frames },
            Part::RadarMedia { media: image },
            Part::InputText { text: audio },
            Part::RadarMedia { media: sound },
        ] = output.parts.as_slice()
        else {
            panic!("Unexpected video output: {}", output.summary());
        };
        assert!(frames.contains("page-two") && frames.contains("Frame at 1.5"));
        assert!(audio.contains("Audio at 1.5"));
        assert_eq!(std::fs::read(&image.path)?, png);
        assert_eq!(std::fs::read(&sound.path)?, wav);
        Ok(())
    }
}
