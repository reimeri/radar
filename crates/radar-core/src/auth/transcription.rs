use super::Auth;
use anyhow::{Result, ensure};
use reqwest::multipart::{Form, Part};
use serde::Deserialize;
use std::sync::Arc;

const ENDPOINT: &str = "https://chatgpt.com/backend-api/transcribe";

impl Auth {
    pub async fn transcribe(self: &Arc<Self>, wav: &[u8]) -> Result<String> {
        self.transcribe_at(ENDPOINT, wav).await
    }

    async fn transcribe_at(self: &Arc<Self>, endpoint: &str, wav: &[u8]) -> Result<String> {
        #[derive(Deserialize)]
        struct Transcript {
            text: String,
        }

        let (response, _) = self
            .chatgpt_request(|| {
                let audio = Part::bytes(wav.to_vec())
                    .file_name("audio.wav")
                    .mime_str("audio/wav")
                    .expect("WAV MIME type");
                self.client
                    .post(endpoint)
                    .multipart(Form::new().part("file", audio))
            })
            .await?;
        let status = response.status();
        ensure!(
            status.is_success(),
            "ChatGPT rejected the recording ({status})"
        );
        let transcript = response.json::<Transcript>().await?;
        ensure!(
            !transcript.text.trim().is_empty(),
            "No speech was recognized"
        );
        Ok(transcript.text)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{authenticated_store, header, server};

    #[tokio::test]
    async fn uploads_one_wav_and_rejects_empty_transcripts() {
        let dir = tempfile::tempdir().unwrap();
        let auth = Auth::new(authenticated_store(dir.path().into())).unwrap();
        let (url, mut requests, task) = server([
            (200, r#"{"text":"Use ø here."}"#.into()),
            (200, r#"{"text":" "}"#.into()),
        ])
        .await;
        let endpoint = format!("{url}/transcribe");
        let clip = b"RIFF\0\x01\r\n";
        assert_eq!(
            auth.transcribe_at(&endpoint, clip).await.unwrap(),
            "Use ø here."
        );
        assert!(auth.transcribe_at(&endpoint, clip).await.is_err());
        task.await.unwrap();
        let request = requests.recv().await.unwrap();
        assert!(request.starts_with("POST /transcribe "));
        assert_eq!(
            header(&request, "authorization"),
            Some("Bearer fixture-access")
        );
        assert_eq!(
            header(&request, "chatgpt-account-id"),
            Some("fixture-account")
        );
        let boundary = header(&request, "content-type")
            .unwrap()
            .strip_prefix("multipart/form-data; boundary=")
            .unwrap();
        let body = request.split_once("\r\n\r\n").unwrap().1;
        let (part, bytes) = body.split_once("\r\n\r\n").unwrap();
        assert!(part.starts_with(&format!("--{boundary}\r\n")));
        assert!(part.contains("name=\"file\"; filename=\"audio.wav\""));
        assert!(
            part.to_ascii_lowercase()
                .contains("content-type: audio/wav")
        );
        assert_eq!(
            bytes.as_bytes(),
            [
                clip.as_slice(),
                format!("\r\n--{boundary}--\r\n").as_bytes()
            ]
            .concat()
        );
    }
}
