use super::Auth;
use anyhow::{Context, Result, bail, ensure};
use futures_util::TryStreamExt;
use reqwest::Url;
use serde_json::{Value, json};
use std::{sync::Arc, time::Duration};
use tokio::io::{AsyncBufRead, AsyncBufReadExt};
use tokio_util::io::StreamReader;

const PROTOCOL: &str = "2025-06-18";

pub(crate) struct Apps {
    pub auth: Arc<Auth>,
    pub base: String,
}

impl Apps {
    async fn rpc(&self, method: &str, params: Value) -> Result<Value> {
        let mut body = json!({"jsonrpc":"2.0","method":method,"params":params});
        let notification = method == "notifications/initialized";
        if !notification {
            body["id"] = json!(1);
        }
        let (response, _) = self
            .auth
            .chatgpt_request(|| {
                let request = self
                    .auth
                    .client
                    .post(format!("{}/ps/mcp", self.base))
                    .header("X-OpenAI-Product-Sku", "codex")
                    .header("Accept", "application/json, text/event-stream")
                    .timeout(Duration::from_secs(600))
                    .json(&body);
                if method == "initialize" {
                    request
                } else {
                    request.header("MCP-Protocol-Version", PROTOCOL)
                }
            })
            .await?;
        ensure!(
            response.status().is_success(),
            "ChatGPT Apps {method} failed ({})",
            response.status()
        );
        if notification {
            return Ok(Value::Null);
        }
        let events = response
            .headers()
            .get("content-type")
            .is_some_and(|v| v.as_bytes().starts_with(b"text/event-stream"));
        let mut reply = if events {
            event_reply(StreamReader::new(
                response.bytes_stream().map_err(std::io::Error::other),
            ))
            .await?
        } else {
            response.json::<Value>().await?
        };
        if let Some(error) = reply.get("error") {
            bail!("ChatGPT Apps rejected {method} (code {})", error["code"]);
        }
        ensure!(
            reply["id"] == 1 && reply["result"].is_object(),
            "Missing ChatGPT Apps {method} result"
        );
        Ok(reply["result"].take())
    }

    pub async fn connect(&self, connector: &str, name: &str) -> Result<()> {
        self.rpc(
            "initialize",
            json!({"protocolVersion":PROTOCOL,"capabilities":{},
            "clientInfo":{"name":"radar","version":env!("CARGO_PKG_VERSION")}}),
        )
        .await?;
        self.rpc("notifications/initialized", json!({})).await?;
        let mut params = json!({});
        loop {
            let page = self.rpc("tools/list", params).await?;
            if page["tools"]
                .as_array()
                .context("Missing Apps catalog")?
                .iter()
                .any(|t| t["name"] == name && t["_meta"]["connector_id"] == connector)
            {
                return Ok(());
            }
            let Some(cursor) = page["nextCursor"].as_str() else {
                bail!(
                    "{name} unavailable. Check connector access in ChatGPT or Codex for this workspace."
                );
            };
            params = json!({"cursor":cursor});
        }
    }

    pub async fn call(&self, name: &str, arguments: &Value) -> Result<Value> {
        self.rpc("tools/call", json!({"name":name,"arguments":arguments}))
            .await
    }

    pub async fn download(&self, link: &Value) -> Result<Vec<u8>> {
        let url = Url::parse(
            link["_meta"]["openai/downloadUrl"]
                .as_str()
                .context("Missing download URL")?,
        )?;
        ensure!(
            url.as_str().starts_with(&format!("{}/", self.base))
                || url.scheme() == "https"
                    && url
                        .host_str()
                        .is_some_and(|host| host.starts_with("sdmnt")
                            && host.ends_with(".oaiusercontent.com")),
            "Unexpected Sound download location"
        );
        let response = self
            .auth
            .client
            .get(url)
            .send()
            .await
            .map_err(reqwest::Error::without_url)?;
        ensure!(
            response.status() == 200,
            "Sound download failed ({})",
            response.status()
        );
        let bytes = response
            .bytes()
            .await
            .map_err(reqwest::Error::without_url)?;
        ensure!(
            !bytes.is_empty() && link["size"] == bytes.len(),
            "Incomplete Sound download"
        );
        Ok(bytes.to_vec())
    }

    pub async fn upload(&self, name: &str, mime: &str, source: tokio::fs::File) -> Result<Value> {
        let size = source.metadata().await?.len();
        let create = json!({"file_name":name,"file_size":size,"use_case":"codex"});
        let (response, _) = self
            .auth
            .chatgpt_request(|| {
                self.auth
                    .client
                    .post(format!("{}/files", self.base))
                    .json(&create)
            })
            .await?;
        let file = response.error_for_status()?.json::<Value>().await?;
        let id = file["file_id"].as_str().context("Missing upload ID")?;
        let url = file["upload_url"].as_str().context("Missing upload URL")?;
        let mut request = self
            .auth
            .client
            .put(url)
            .header("x-ms-blob-type", "BlockBlob");
        if let Some(headers) = file["upload_headers"].as_object() {
            for (key, value) in headers {
                request = request.header(key, value.as_str().context("Invalid upload header")?);
            }
        }
        let response = request
            .timeout(Duration::from_secs(600))
            .header(reqwest::header::CONTENT_LENGTH, size)
            .body(source)
            .send()
            .await
            .map_err(reqwest::Error::without_url)?;
        ensure!(
            response.status().is_success(),
            "File upload failed ({})",
            response.status()
        );
        let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
        loop {
            let (response, _) = self
                .auth
                .chatgpt_request(|| {
                    self.auth
                        .client
                        .post(format!("{}/files/{id}/uploaded", self.base))
                        .json(&json!({}))
                })
                .await?;
            let result = response.error_for_status()?.json::<Value>().await?;
            match result["status"].as_str() {
                Some("success") => {
                    return Ok(
                        json!({"file_id":id,"download_url":result["download_url"].as_str().context("Missing file link")?,"file_name":name,"mime_type":mime}),
                    );
                }
                Some("retry") if tokio::time::Instant::now() < deadline => {
                    tokio::time::sleep(Duration::from_millis(250)).await
                }
                _ => bail!("Could not finalize file upload"),
            }
        }
    }
}

async fn event_reply(body: impl AsyncBufRead + Unpin) -> Result<Value> {
    let mut lines = body.lines();
    let mut data = String::new();
    while let Some(line) = lines.next_line().await? {
        if let Some(value) = line.strip_prefix("data:") {
            data.push_str(value);
            data.push('\n');
        } else if line.is_empty() && !data.is_empty() {
            let reply: Value = serde_json::from_str(&data)?;
            if reply["id"] == 1 {
                return Ok(reply);
            }
            data.clear();
        }
    }
    bail!("ChatGPT Apps stream ended before the task receipt")
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn stream_skips_progress_until_rpc_result() {
        let reply=event_reply(b": keepalive\r\n\r\ndata: {\"method\":\"notifications/progress\"}\n\nevent: message\ndata: {\"id\":1,\ndata: \"result\":{\"content\":[]}}\n\n".as_slice()).await.unwrap();
        assert_eq!(reply["result"]["content"], json!([]));
        assert!(
            event_reply(b"data: {\"method\":\"notifications/progress\"}\n\n".as_slice())
                .await
                .is_err()
        );
    }
}
