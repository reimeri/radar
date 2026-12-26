use anyhow::{Context, Result};
use serde::Serialize;
use std::{
    fs::{File, OpenOptions},
    io::{self, Write},
    os::unix::fs::OpenOptionsExt,
    path::PathBuf,
};

pub(crate) const DEFAULT_OUTPUT_TOKENS: usize = 10_000;

pub(crate) fn character_budget(tokens: usize) -> usize {
    tokens.min(100_000) * 4
}

pub(crate) fn preserve_default(text: &str) -> String {
    preserve_text(text, character_budget(DEFAULT_OUTPUT_TOKENS))
}

fn redact_prefix(bytes: &mut Vec<u8>, secrets: &[&[u8]], eof: bool, mut emit: impl FnMut(&[u8])) {
    let keep = if eof {
        0
    } else {
        secrets
            .iter()
            .map(|s| s.len())
            .max()
            .unwrap_or(0)
            .saturating_sub(1)
    };
    let end = bytes.len().saturating_sub(keep);
    let mut at = 0;
    let mut matches: Vec<_> = secrets
        .iter()
        .copied()
        .filter(|s| !s.is_empty())
        .map(|s| (s, memchr::memmem::find(bytes, s)))
        .collect();
    while at < end {
        let found = matches
            .iter()
            .filter_map(|(s, next)| next.map(|i| (i, s.len())))
            .min_by_key(|&(offset, len)| (offset, std::cmp::Reverse(len)));
        let Some((start, len)) = found.filter(|(start, _)| *start < end) else {
            emit(&bytes[at..end]);
            at = end;
            break;
        };
        emit(&bytes[at..start]);
        emit(b"[redacted]");
        at = start + len;
        for (secret, next) in &mut matches {
            if next.is_some_and(|i| i < at) {
                *next = memchr::memmem::find(&bytes[at..], secret).map(|i| at + i);
            }
        }
    }
    bytes.drain(..at);
}

pub(crate) fn redact(mut bytes: Vec<u8>, secrets: &[&[u8]]) -> Vec<u8> {
    let mut redacted = Vec::new();
    redact_prefix(&mut bytes, secrets, true, |part| {
        redacted.extend_from_slice(part)
    });
    redacted
}

pub(crate) enum ResponseBody {
    Complete(Vec<u8>),
    Interrupted(reqwest::Error, Vec<u8>),
    Oversized(String),
}

pub(crate) async fn receive_response(
    mut response: reqwest::Response,
    limit: usize,
    secrets: &[&[u8]],
) -> Result<ResponseBody> {
    let mut body = Vec::new();
    while body.len() <= limit {
        match response.chunk().await {
            Ok(Some(chunk)) => body.extend_from_slice(&chunk),
            Ok(None) => return Ok(ResponseBody::Complete(body)),
            Err(error) => return Ok(ResponseBody::Interrupted(error, redact(body, secrets))),
        }
    }

    let mut keys: Vec<_> = secrets.iter().map(|secret| secret.to_vec()).collect();
    let mut spool = OutputBuffer::default();
    let interrupted = loop {
        (spool, body, keys) = tokio::task::spawn_blocking(move || {
            let secrets: Vec<_> = keys.iter().map(Vec::as_slice).collect();
            redact_prefix(&mut body, &secrets, false, |part| {
                for chunk in part.chunks(64 * 1024) {
                    spool.append(chunk, 0);
                }
            });
            body.shrink_to(64 * 1024);
            (spool, body, keys)
        })
        .await?;
        match response.chunk().await {
            Ok(Some(chunk)) => body.extend_from_slice(&chunk),
            Ok(None) => break None,
            Err(error) => break Some(error),
        }
    };
    let last = redact(body, secrets);
    let notice = tokio::task::spawn_blocking(move || {
        spool.append(&last, 0);
        spool.finish_diagnostic()
    })
    .await?;
    Ok(match interrupted {
        Some(error) => ResponseBody::Interrupted(error, notice.into_bytes()),
        None => ResponseBody::Oversized(notice),
    })
}

const PREVIEW_BYTES: usize = 2048;

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
enum Reason {
    Budget,
    NonUtf8,
    Spooled,
}

#[derive(Serialize)]
pub(crate) struct SavedOutput {
    output_file: PathBuf,
    output_bytes: u64,
    output_reason: Reason,
    #[serde(skip_serializing_if = "Option::is_none")]
    invalid_utf8_offset: Option<u64>,
}

impl SavedOutput {
    pub(crate) fn save(bytes: &[u8]) -> Result<Self> {
        let mut spill = Spill::new()?;
        spill.file.write_all(bytes)?;
        spill.stats.bytes = bytes.len() as u64;
        spill.stats.invalid_utf8_offset = std::str::from_utf8(bytes)
            .err()
            .map(|error| error.valid_up_to() as u64);
        Ok(spill.metadata(Reason::Budget))
    }

    pub(crate) fn notice(&self, prefix: &[u8], suffix: &[u8], characters: usize) -> String {
        let reason = match self.output_reason {
            Reason::NonUtf8 => format!(
                "Invalid UTF-8 at byte offset {} (zero-based). Increasing the budget won't help. Inspect bytes with od -Ax -tx1 or decode explicitly.",
                self.invalid_utf8_offset.expect("invalid UTF-8 offset")
            ),
            Reason::Budget => "Inline output budget exceeded. Read selected lines with sed -n or search with rg instead of printing the whole file.".into(),
            Reason::Spooled => "Output streamed to disk. Read selected lines with sed -n or search with rg instead of printing the whole file.".into(),
        };
        let mut notice = format!(
            "{reason}\nOutput saved in full ({} bytes).\nPath: {}",
            self.output_bytes,
            self.output_file.display()
        );
        let prefix = &prefix[..prefix.len().min(PREVIEW_BYTES)];
        let valid = prefix
            .utf8_chunks()
            .next()
            .map_or("", |chunk| chunk.valid());
        if characters == 0 || valid.is_empty() || valid.contains('\0') {
            return notice;
        }
        notice.push_str("\nPartial preview (full output at the path above):\n");
        if self.invalid_utf8_offset.is_some()
            || (valid.len() as u64 == self.output_bytes && valid.chars().count() <= characters)
        {
            notice.extend(valid.chars().take(characters));
            return notice;
        }
        notice.extend(valid.chars().take(characters.div_ceil(2)));
        let suffix = &suffix[suffix.len().saturating_sub(PREVIEW_BYTES)..];
        let tail = suffix
            .utf8_chunks()
            .last()
            .expect("nonempty output")
            .valid();
        if characters > 1 && !tail.contains('\0') {
            let start = tail
                .char_indices()
                .rev()
                .nth(characters / 2 - 1)
                .map_or(0, |(i, _)| i);
            notice.push_str("\n…\n");
            notice.push_str(&tail[start..]);
        }
        notice
    }
}

pub(crate) struct Prepared {
    pub text: String,
    pub saved: Option<SavedOutput>,
}

#[derive(Default)]
struct SpillStats {
    bytes: u64,
    checked: u64,
    invalid_utf8_offset: Option<u64>,
    prefix: Vec<u8>,
    suffix: Vec<u8>,
}

struct Spill {
    file: File,
    path: PathBuf,
    stats: SpillStats,
}
impl Spill {
    fn new() -> Result<Self> {
        let path = PathBuf::from(format!("/tmp/radar-output-{}", uuid::Uuid::new_v4()));
        let file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)
            .with_context(|| format!("Could not create output file {}", path.display()))?;
        Ok(Self {
            file,
            path,
            stats: SpillStats::default(),
        })
    }

    fn metadata(&self, reason: Reason) -> SavedOutput {
        SavedOutput {
            output_file: self.path.clone(),
            output_bytes: self.stats.bytes,
            output_reason: if self.stats.invalid_utf8_offset.is_some() {
                Reason::NonUtf8
            } else {
                reason
            },
            invalid_utf8_offset: self.stats.invalid_utf8_offset,
        }
    }

    fn write(&mut self, pending: &mut Vec<u8>, finished: bool) -> Result<()> {
        let stats = &mut self.stats;
        let mut end = pending.len();
        if stats.invalid_utf8_offset.is_none() {
            let from = (stats.checked - stats.bytes) as usize;
            if let Err(error) = std::str::from_utf8(&pending[from..]) {
                let offset = from + error.valid_up_to();
                if !finished && error.error_len().is_none() {
                    end = offset;
                } else {
                    stats.invalid_utf8_offset = Some(stats.bytes + offset as u64);
                }
            }
            stats.checked = stats.bytes + end as u64;
        }
        let mut written = 0;
        let result = (|| -> io::Result<()> {
            while written < end {
                match self.file.write(&pending[written..end]) {
                    Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
                    Ok(n) => written += n,
                    Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                    Err(error) => return Err(error),
                }
            }
            Ok(())
        })();
        let preview = written.min(PREVIEW_BYTES - stats.prefix.len());
        stats.prefix.extend_from_slice(&pending[..preview]);
        let tail = &pending[written.saturating_sub(PREVIEW_BYTES)..written];
        stats
            .suffix
            .drain(..(stats.suffix.len() + tail.len()).saturating_sub(PREVIEW_BYTES));
        stats.suffix.extend_from_slice(tail);
        stats.bytes += written as u64;
        pending.drain(..written);
        result.with_context(|| format!("Could not save complete output to {}", self.path.display()))
    }
}

#[derive(Default)]
pub(crate) struct OutputBuffer {
    pending: Vec<u8>,
    spill: Option<Spill>,
    spill_failed: bool,
}
impl OutputBuffer {
    pub(crate) fn is_empty(&self) -> bool {
        self.pending.is_empty() && self.spill.is_none()
    }

    pub(crate) fn byte_len(&self) -> u64 {
        self.spill.as_ref().map_or(0, |spill| spill.stats.bytes) + self.pending.len() as u64
    }

    pub(crate) fn would_spill(&self, incoming: usize, memory_limit: usize) -> bool {
        !self.spill_failed && self.pending.len() + incoming > memory_limit
    }

    pub(crate) fn append(&mut self, bytes: &[u8], memory_limit: usize) {
        let flush = self.would_spill(bytes.len(), memory_limit);
        self.pending.extend_from_slice(bytes);
        if flush && self.flush(false).is_err() {
            self.spill_failed = true;
        }
    }

    fn flush(&mut self, finished: bool) -> Result<()> {
        if self.spill.is_none() {
            self.spill = Some(Spill::new()?);
        }
        self.spill
            .as_mut()
            .expect("created spill file")
            .write(&mut self.pending, finished)?;
        self.spill_failed = false;
        Ok(())
    }

    pub(crate) fn finish_diagnostic(mut self) -> String {
        match self.read(0, true) {
            Ok(result) => result.text,
            Err(error) => {
                let prefix = self.spill.as_ref().map(|spill| {
                    format!(
                        "Saved prefix ({} bytes): {}",
                        spill.stats.bytes,
                        spill.path.display()
                    )
                });
                format!(
                    "Could not finish saving diagnostics: {error:#}. {}Remaining bytes:\n{}",
                    prefix.map(|p| p + "\n").unwrap_or_default(),
                    preserve_bytes(&self.pending, usize::MAX)
                )
            }
        }
    }
    pub(crate) fn read(&mut self, characters: usize, finished: bool) -> Result<Prepared> {
        let result = self.prepare(characters, finished)?;
        if result.saved.is_none() {
            self.pending.drain(..result.text.len());
        }
        self.spill = None;
        Ok(result)
    }

    pub(crate) fn prepare_read(&mut self, characters: usize) -> Result<String> {
        Ok(self.prepare(characters, true)?.text)
    }

    fn prepare(&mut self, characters: usize, finished: bool) -> Result<Prepared> {
        if self.spill.is_none() && !self.spill_failed {
            let text = match std::str::from_utf8(&self.pending) {
                Err(error) if !finished && error.error_len().is_none() => {
                    std::str::from_utf8(&self.pending[..error.valid_up_to()])
                }
                other => other,
            };
            if let Ok(text) = text
                && text.chars().count() <= characters
            {
                return Ok(Prepared {
                    text: text.to_owned(),
                    saved: None,
                });
            }
        }
        let reason = if self.spill.is_some() {
            Reason::Spooled
        } else {
            Reason::Budget
        };
        self.flush(finished).context("Output is retained for retry. Check /tmp disk space and permissions, then poll again; do not rerun the command")?;
        let spill = self.spill.as_ref().expect("flushed spill file");
        let saved = spill.metadata(reason);
        Ok(Prepared {
            text: saved.notice(&spill.stats.prefix, &spill.stats.suffix, characters),
            saved: Some(saved),
        })
    }
}

pub(crate) fn preserve_text(text: &str, characters: usize) -> String {
    preserve_bytes(text.as_bytes(), characters)
}

pub(crate) fn preserve_bytes(bytes: &[u8], characters: usize) -> String {
    if bytes.len() <= characters.saturating_mul(4)
        && let Ok(text) = std::str::from_utf8(bytes)
        && text.chars().count() <= characters
    {
        return text.to_owned();
    }
    match SavedOutput::save(bytes) {
        Ok(saved) => saved.notice(&[], &[], 0),
        Err(error) => {
            let complete = match std::str::from_utf8(bytes) {
                Ok(text) => text.to_owned(),
                Err(_) => {
                    use std::fmt::Write;
                    let mut hex = String::from("Complete raw bytes in hexadecimal:\n");
                    for byte in bytes {
                        write!(&mut hex, "{byte:02x}").expect("write to String");
                    }
                    hex
                }
            };
            format!(
                "[Could not preserve oversized data in /tmp: {error:#}. Returning the complete data inline.]\n{complete}"
            )
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::saved_output;

    #[tokio::test]
    async fn oversized_response_preserves_the_whole_redacted_body() {
        let (url, _requests, server) =
            crate::test_support::server([(200, "prefix secret λ suffix".into())]).await;
        let response = reqwest::get(url).await.unwrap();
        let ResponseBody::Oversized(notice) =
            receive_response(response, 8, &[b"secret"]).await.unwrap()
        else {
            panic!("expected an oversized response");
        };
        assert_eq!(
            saved_output(&notice),
            "prefix [redacted] λ suffix".as_bytes()
        );
        server.await.unwrap();
    }

    #[test]
    fn diagnostics_redact_split_and_overlapping_secrets_without_changing_other_bytes() {
        let secrets: &[&[u8]] = &[b"key", b"key-long"];
        let mut tail = Vec::new();
        let mut output = Vec::new();
        for chunk in [b"\xffke".as_slice(), b"y-lo", b"ng:ke", b"y!"] {
            tail.extend_from_slice(chunk);
            redact_prefix(&mut tail, secrets, false, |part| {
                output.extend_from_slice(part)
            });
        }
        redact_prefix(&mut tail, secrets, true, |part| {
            output.extend_from_slice(part)
        });
        assert_eq!(output, b"\xff[redacted]:[redacted]!");
    }
    #[test]
    fn budgets_preserve_unicode_boundaries_and_zero_budget_output() {
        let text = "first λ\nimportant middle 界\nlast";
        let characters = text.chars().count();
        assert_eq!(preserve_text(text, characters), text);
        for budget in [0, characters - 1] {
            let notice = preserve_text(text, budget);
            assert_eq!(saved_output(&notice), text.as_bytes());
            assert!(!notice.contains("important middle"));
        }
        assert_eq!(preserve_text("", 0), "");
        assert!(character_budget(usize::MAX) >= character_budget(DEFAULT_OUTPUT_TOKENS));
    }

    #[test]
    fn streamed_spills_are_complete_immutable_and_consume_only_new_bytes() {
        let mut buffer = OutputBuffer::default();
        let bytes: Vec<_> = (0..937)
            .map(|i| b"abcdefghijklmnopqrstuvwxyz0123456789"[(i * 17 + i / 29) % 36])
            .collect();
        for chunk in bytes.chunks(193) {
            buffer.append(chunk, 256);
        }
        let notice = buffer.read(usize::MAX, true).unwrap().text;
        assert_eq!(saved_output(&notice), bytes);
        buffer.append(b"new bytes", 1024);
        assert_eq!(buffer.read(100, true).unwrap().text, "new bytes");
        assert_eq!(buffer.read(0, true).unwrap().text, "");
        drop(buffer);
        assert_eq!(saved_output(&notice), bytes);
    }

    #[test]
    fn streaming_utf8_across_flushes_keeps_offsets_and_preview_boundaries() {
        let mut buffer = OutputBuffer::default();
        for part in [b"start\xe7".as_slice(), b"\x95", b"\x8c-end"] {
            buffer.append(part, 0);
        }
        let result = buffer.read(9, true).unwrap();
        let saved = serde_json::to_value(result.saved).unwrap();
        assert_eq!(saved["output_reason"], "spooled");
        assert!(saved.get("invalid_utf8_offset").is_none());
        assert!(result.text.contains("start"));
        assert!(!result.text.contains('界'));
        assert!(result.text.ends_with("-end"));
        assert_eq!(saved_output(&result.text), "start界-end".as_bytes());

        buffer.append(b"previous\xe7", 0);
        let poll = buffer.read(4, false).unwrap();
        assert_eq!(saved_output(&poll.text), b"previous");
        buffer.append(b"\x95", 32);
        assert!(buffer.read(4, false).unwrap().text.is_empty());
        buffer.append(b"\x8c", 32);
        assert_eq!(buffer.read(4, true).unwrap().text, "界");

        buffer.append("λ-data".as_bytes(), 0);
        buffer.append(b"x\xffafter", 0);
        let result = buffer.read(100, true).unwrap();
        let saved = serde_json::to_value(result.saved).unwrap();
        assert_eq!(saved["output_reason"], "non_utf8");
        assert_eq!(saved["invalid_utf8_offset"], 8);
        assert_eq!(saved_output(&result.text), b"\xce\xbb-datax\xffafter");
    }

    #[test]
    fn failed_spill_keeps_unwritten_bytes_and_can_be_retried() {
        let mut buffer = OutputBuffer {
            spill: Some(Spill {
                file: OpenOptions::new().write(true).open("/dev/full").unwrap(),
                path: PathBuf::from("/dev/full"),
                stats: SpillStats::default(),
            }),
            ..Default::default()
        };
        buffer.append(b"before", 0);
        buffer.append(b"\xffafter", 0);
        assert!(buffer.read(100, true).is_err());
        buffer.spill = Some(Spill::new().unwrap());
        assert_eq!(
            saved_output(&buffer.read(100, true).unwrap().text),
            b"before\xffafter"
        );
        assert_eq!(buffer.read(100, true).unwrap().text, "");
    }
}
