mod microphone;
use crate::media::Media;
use anyhow::{Context, Result, bail, ensure};
pub use microphone::{Clip, Microphone};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    path::{Path, PathBuf},
    process::Command,
};

const MAX_AUDIO_BYTES: u64 = ((50 * 1024 * 1024 - 23) / 4) * 3;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Recording {
    Audio { mime: String },
    LocalOnly { reason: String },
}

impl Recording {
    pub(crate) fn inspect(name: &Path, snapshot: &Path, bytes: u64) -> Option<Self> {
        let extension = name.extension()?.to_str()?.to_ascii_lowercase();
        if !matches!(
            extension.as_str(),
            "wav" | "mp3" | "m4a" | "ogg" | "opus" | "webm"
        ) {
            return None;
        }
        Some(match probe_audio(snapshot, bytes) {
            Ok(mime) => Self::Audio { mime: mime.into() },
            Err(error) => Self::LocalOnly {
                reason: format!("{error:#}"),
            },
        })
    }

    pub(crate) fn append(&self, parts: &mut Vec<Value>, path: &Path, bytes: u64) {
        parts.push(match self {
            Self::Audio { mime } => json!({"type":"radar_media","media":Media::audio(path.into(), mime.clone(), bytes as usize)}),
            Self::LocalOnly { reason } => json!({"type":"input_text","text":format!("Local file only; not sent as audio: {reason}")}),
        });
    }
}

pub fn executable(name: &str) -> PathBuf {
    match std::env::var_os("RADAR_MEDIA_TOOLS") {
        Some(dir) => PathBuf::from(dir).join(name),
        None => name.into(),
    }
}

pub(crate) struct Probe {
    pub format: Value,
    pub video: bool,
    audio: bool,
}

pub(crate) fn probe(path: &Path) -> Result<Probe> {
    let output = Command::new(executable("timeout"))
        .args(["-s", "KILL", "5s"])
        .arg(executable("ffprobe"))
        .args([
            "-v",
            "error",
            "-protocol_whitelist",
            "file",
            "-show_entries",
            "format=format_name,duration:format_tags=major_brand:stream=codec_type:stream_disposition=attached_pic",
            "-of",
            "json",
            "-i",
        ])
        .arg(path)
        .output()
        .context("Cannot run timeout. Install coreutils and reattach the recording.")?;
    match output.status.code() {
        Some(126 | 127) => bail!("Cannot run ffprobe. Install FFmpeg and reattach the recording."),
        Some(124 | 137) | None => {
            bail!("Media inspection timed out. Check the recording and retry.")
        }
        _ => {}
    }
    ensure!(
        output.status.success(),
        "ffprobe could not identify the media. Check the recording or convert it to a supported format."
    );
    let mut probe: Value = serde_json::from_slice(&output.stdout)?;
    let streams = probe["streams"]
        .as_array()
        .context("Missing recording streams")?;
    Ok(Probe {
        video: streams
            .iter()
            .any(|s| s["codec_type"] == "video" && s["disposition"]["attached_pic"] != 1),
        audio: streams.iter().any(|s| s["codec_type"] == "audio"),
        format: probe["format"].take(),
    })
}

pub(crate) fn probe_audio(path: &Path, bytes: u64) -> Result<&'static str> {
    ensure!(
        bytes <= MAX_AUDIO_BYTES,
        "Audio exceeds the 50 MiB encoded limit. Use a shorter or more compressed clip."
    );
    let probe = probe(path)?;
    ensure!(!probe.video, "Recording contains video.");
    ensure!(probe.audio, "Recording contains no audio.");
    let mime = match probe.format["format_name"].as_str() {
        Some("wav") => "audio/wav",
        Some("mp3") => "audio/mpeg",
        Some("ogg") => "audio/ogg",
        Some("mov,mp4,m4a,3gp,3g2,mj2") => "audio/mp4",
        Some("matroska,webm") => "audio/webm",
        _ => bail!("Unsupported audio container. Convert to WAV, MP3, M4A, audio WebM or Ogg."),
    };
    if let Some(duration) = probe.format["duration"].as_str() {
        let seconds = duration.parse::<f64>()?;
        ensure!(seconds >= 0.025, "Use a clip at least 25 ms long.");
        ensure!(
            seconds <= 1200.,
            "Recording exceeds 20 minutes. Use a shorter clip."
        );
    }
    Ok(mime)
}
