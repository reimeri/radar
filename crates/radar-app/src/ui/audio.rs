use super::{Icon, Message, theme};
use anyhow::{Context, Result, ensure};
use iced::{
    Element, Task,
    widget::{row, slider, text},
};
use radar_core::recording::executable;
use std::{
    path::{Path, PathBuf},
    time::Instant,
};
use tokio::process::Command;

pub fn supported(path: &Path) -> bool {
    path.extension().is_some_and(|ext| {
        ["wav", "mp3", "ogg", "opus", "m4a", "webm", "flac", "aac"]
            .iter()
            .any(|format| ext.eq_ignore_ascii_case(format))
    })
}

#[derive(Debug, Clone)]
pub enum Action {
    Toggle(PathBuf, Option<f32>),
    Ready(u64, Result<f32, String>),
    Finished(u64, Result<(), String>),
    Seek {
        path: PathBuf,
        duration: f32,
        seconds: f32,
    },
    Release,
    Tick,
}

#[derive(Default)]
pub struct Player {
    path: Option<PathBuf>,
    duration: f32,
    offset: f32,
    started: Option<Instant>,
    job: Option<iced::task::Handle>,
    resume_on_release: bool,
    generation: u64,
}

impl Player {
    pub fn clear(&mut self) {
        *self = Self {
            generation: self.generation + 1,
            ..Self::default()
        };
    }

    pub fn active(&self) -> bool {
        self.started.is_some()
    }

    pub fn clear_for(&mut self, path: &Path) {
        if self.path.as_deref() == Some(path) {
            self.clear();
        }
    }

    pub(super) fn position(&self, path: &Path) -> f32 {
        if self.path.as_deref() != Some(path) {
            return 0.;
        }
        (self.offset
            + self
                .started
                .map_or(0., |start| start.elapsed().as_secs_f32()))
        .min(self.duration)
    }

    pub fn view(&self, path: &Path) -> Element<'static, Message> {
        self.controls(path)
            .push(
                theme::button(Icon::ArrowUpRight.view(14.))
                    .style(theme::text_button)
                    .on_press(Message::OpenExternalFile(path.into())),
            )
            .into()
    }

    pub fn controls(&self, path: &Path) -> iced::widget::Row<'static, Message> {
        if self.path.as_deref() == Some(path) && self.duration > 0. {
            return self.transport(path, self.duration);
        }
        row![self.toggle(path, None)]
            .spacing(8)
            .align_y(iced::Center)
    }

    fn toggle(&self, path: &Path, duration: Option<f32>) -> Element<'static, Message> {
        let icon = if self.path.as_deref() == Some(path) && self.job.is_some() {
            Icon::Pause
        } else {
            Icon::Play
        };
        let label = if duration.is_some() {
            icon.view(16.)
        } else {
            icon.label("Play audio", 12.)
        };
        theme::button(label)
            .on_press(Message::Audio(Action::Toggle(path.into(), duration)))
            .into()
    }

    pub fn transport(&self, path: &Path, duration: f32) -> iced::widget::Row<'static, Message> {
        let at = self.position(path);
        let clock = |s: f32| format!("{}:{:02}", s as u32 / 60, s as u32 % 60);
        let toggle = self.toggle(path, Some(duration));
        let path = path.to_owned();
        row![
            toggle,
            slider(0.0..=duration, at, move |seconds| Message::Audio(
                Action::Seek {
                    path: path.clone(),
                    duration,
                    seconds
                }
            ))
            .step(0.05_f32)
            .on_release(Message::Audio(Action::Release)),
            text(format!("{} / {}", clock(at), clock(duration))).size(12)
        ]
        .spacing(8)
        .align_y(iced::Center)
    }

    pub fn update(&mut self, action: Action, error: &mut Option<String>) -> Task<Message> {
        match action {
            Action::Toggle(path, _) if self.path.as_ref() == Some(&path) && self.job.is_some() => {
                self.offset = self.position(&path);
                self.started = None;
                self.job = None;
                self.generation += 1;
            }
            Action::Toggle(path, known)
                if self.path.as_ref() != Some(&path) || self.duration == 0. =>
            {
                self.clear();
                self.path = Some(path.clone());
                if let Some(duration) = known {
                    self.duration = duration;
                    return self.start();
                }
                let generation = self.generation;
                let (task, handle) = Task::perform(
                    async move { duration(path).await.map_err(|e| format!("{e:#}")) },
                    move |r| Message::Audio(Action::Ready(generation, r)),
                )
                .abortable();
                self.job = Some(handle.abort_on_drop());
                return task;
            }
            Action::Toggle(..) => return self.start(),
            Action::Ready(id, result) if id == self.generation => match result {
                Ok(duration) => {
                    self.duration = duration;
                    return self.start();
                }
                Err(e) => {
                    self.clear();
                    *error = Some(e);
                }
            },
            Action::Seek {
                path,
                duration,
                seconds,
            } => {
                if self.path.as_ref() != Some(&path) || self.duration == 0. {
                    self.clear();
                    self.path = Some(path);
                    self.duration = duration;
                } else if self.job.take().is_some() {
                    self.resume_on_release = true;
                    self.generation += 1;
                }
                self.offset = seconds;
                self.started = None;
            }
            Action::Release if self.resume_on_release => return self.start(),
            Action::Finished(id, result) if id == self.generation => {
                self.started = None;
                self.job = None;
                self.offset = 0.;
                if let Err(e) = result {
                    *error = Some(e);
                }
            }
            _ => {}
        }
        Task::none()
    }

    fn start(&mut self) -> Task<Message> {
        self.resume_on_release = false;
        self.generation += 1;
        let id = self.generation;
        let path = self.path.clone().expect("selected audio");
        if self.offset >= self.duration {
            self.offset = 0.;
        }
        let offset = self.offset;
        self.started = Some(Instant::now());
        let (task, handle) = Task::perform(
            async move { play(path, offset).await.map_err(|e| format!("{e:#}")) },
            move |r| Message::Audio(Action::Finished(id, r)),
        )
        .abortable();
        self.job = Some(handle.abort_on_drop());
        task
    }
}

pub(super) async fn duration(path: PathBuf) -> Result<f32> {
    let output = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        Command::new(executable("ffprobe"))
            .kill_on_drop(true)
            .args([
                "-v",
                "error",
                "-protocol_whitelist",
                "file",
                "-show_entries",
                "format=duration",
                "-of",
                "csv=p=0",
                "-i",
            ])
            .arg(&path)
            .output(),
    )
    .await
    .context("Audio inspection timed out")?
    .context("Install FFmpeg to play recordings")?;
    let seconds = std::str::from_utf8(&output.stdout)?
        .trim()
        .parse::<f32>()
        .with_context(|| format!("Cannot read audio duration for {}", path.display()))?;
    ensure!(
        seconds.is_finite() && seconds > 0.,
        "Missing recording duration"
    );
    Ok(seconds)
}

async fn play(path: PathBuf, offset: f32) -> Result<()> {
    let (pcm, sink) = std::io::pipe()?;
    let mut decoder = Command::new(executable("ffmpeg"))
        .kill_on_drop(true)
        .args([
            "-nostdin",
            "-v",
            "error",
            "-protocol_whitelist",
            "file",
            "-ss",
            &offset.to_string(),
            "-i",
        ])
        .arg(path)
        .args(["-vn", "-f", "s16le", "-ar", "48000", "-ac", "2", "pipe:1"])
        .stdout(sink)
        .spawn()
        .context("Install FFmpeg to play recordings")?;
    let player = Command::new(executable("pw-play"))
        .kill_on_drop(true)
        .args(["--raw", "--format=s16", "--rate=48000", "--channels=2", "-"])
        .stdin(pcm)
        .status()
        .await
        .context("Install PipeWire tools (pw-play) for playback")?;
    ensure!(
        player.success(),
        "Check PipeWire and the selected audio output"
    );
    ensure!(
        decoder.wait().await?.success(),
        "FFmpeg could not decode this recording"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use iced::futures::StreamExt;

    #[tokio::test]
    async fn seek_resumes_only_active_playback_and_leaving_discards_pending_audio() {
        let mut player = Player::default();
        let path =
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../radar-core/tests/fixtures/tone.wav");
        let mut error = None;
        let probe = async |player: &mut Player, error: &mut Option<String>| {
            let task = player.update(Action::Toggle(path.clone(), None), error);
            let mut stream = iced_runtime::task::into_stream(task).unwrap();
            let Some(iced_runtime::Action::Output(Message::Audio(ready))) = stream.next().await
            else {
                panic!("missing audio probe result");
            };
            let Action::Ready(_, Ok(duration)) = ready else {
                panic!("expected a recording duration")
            };
            (ready, duration)
        };
        let (ready, duration) = probe(&mut player, &mut error).await;
        let _play = player.update(ready, &mut error);
        assert!(player.active(), "{error:?}");
        let seek = Action::Seek {
            path: path.clone(),
            duration,
            seconds: duration / 2.,
        };
        let _ = player.update(seek.clone(), &mut error);
        assert!(!player.active());
        let _resume = player.update(Action::Release, &mut error);
        assert!(player.active());
        let _ = player.update(Action::Toggle(path.clone(), None), &mut error);
        let _ = player.update(seek, &mut error);
        let _ = player.update(Action::Release, &mut error);
        assert!(!player.active());
        let mut player = Player::default();
        let (ready, _) = probe(&mut player, &mut error).await;
        player.clear();
        let _ = player.update(ready, &mut error);
        assert!(!player.active());
    }
}
