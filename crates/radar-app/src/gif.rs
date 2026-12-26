use anyhow::{Context, Result, ensure};
use iced::{Task, widget::image::Handle};
use iced_runtime::image::{Allocation, allocate};
use radar_core::media;
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use tokio::{
    sync::{OwnedSemaphorePermit, mpsc, oneshot},
    time::Instant,
};

const CACHE_BYTES: usize = 8 * 1024 * 1024;
struct Request {
    index: usize,
    reply: oneshot::Sender<Result<Handle>>,
    _permit: OwnedSemaphorePermit,
}

#[derive(Debug)]
enum Source {
    Cached(Vec<Handle>),
    Stream(mpsc::Sender<Request>),
}

#[derive(Debug)]
pub struct Frames {
    delays: Vec<Duration>,
    source: Source,
}

impl Frames {
    pub fn cached(delays: Vec<Duration>, handles: Vec<Handle>) -> Self {
        Self {
            delays,
            source: Source::Cached(handles),
        }
    }

    pub fn still(handle: Handle) -> Self {
        Self::cached(vec![Duration::ZERO], vec![handle])
    }

    pub fn decode(bytes: Arc<Vec<u8>>, cancel: &AtomicBool, max_side: Option<u32>) -> Result<Self> {
        let info = media::gif_info(&bytes, cancel)?;
        let side = max_side.unwrap_or(info.longest_side).min(info.longest_side);
        let scale = f64::from(side) / f64::from(info.longest_side);
        let fitted_bytes = (info.frame_bytes as f64 * scale * scale) as usize;
        let cached_bytes = fitted_bytes * info.delays.len();
        let streamed_bytes = bytes.len() + info.frame_bytes + 2 * fitted_bytes;
        if cached_bytes <= CACHE_BYTES.max(streamed_bytes) {
            let mut handles = Vec::with_capacity(info.delays.len());
            for frame in media::gif_frames(&bytes)? {
                ensure!(!cancel.load(Ordering::Relaxed), "Image decoding cancelled");
                handles.push(crate::image_view::fitted_handle(frame?.into(), side));
            }
            return Ok(Self::cached(info.delays, handles));
        }
        Self::streamed(bytes, info.delays, side)
    }

    fn streamed(bytes: Arc<Vec<u8>>, delays: Vec<Duration>, side: u32) -> Result<Self> {
        let (sender, receiver) = mpsc::channel(1);
        std::thread::Builder::new()
            .name("radar-gif".into())
            .spawn(move || stream(&bytes, receiver, side))?;
        Ok(Self {
            delays,
            source: Source::Stream(sender),
        })
    }

    async fn handle(&self, index: usize) -> Result<Handle> {
        match &self.source {
            Source::Cached(handles) => Ok(handles[index].clone()),
            Source::Stream(sender) => {
                let permit = crate::image_view::DECODERS
                    .clone()
                    .acquire_owned()
                    .await
                    .expect("decoder semaphore");
                let (reply, result) = oneshot::channel();
                sender
                    .send(Request {
                        index,
                        reply,
                        _permit: permit,
                    })
                    .await
                    .context("GIF decoder stopped")?;
                result.await.context("GIF decoder stopped")?
            }
        }
    }
}

fn stream(bytes: &[u8], mut requests: mpsc::Receiver<Request>, side: u32) {
    let mut frames = None;
    let mut next = 0;
    let mut last: Option<(usize, Handle)> = None;
    while let Some(request) = requests.blocking_recv() {
        let Request { index, reply, .. } = request;
        if reply.is_closed() {
            continue;
        }
        if let Some((previous, handle)) = &last
            && *previous == index
        {
            let _ = reply.send(Ok(handle.clone()));
            continue;
        }
        last = None;
        let result = (|| {
            if frames.is_none() || index < next {
                frames = Some(media::gif_frames(bytes)?);
                next = 0;
            }
            let frames = frames.as_mut().expect("GIF decoder initialized");
            loop {
                ensure!(!reply.is_closed(), "GIF frame cancelled");
                let frame = frames
                    .next()
                    .context("GIF ended before the requested frame")??;
                next += 1;
                if next == index + 1 {
                    return Ok(crate::image_view::fitted_handle(frame.into(), side));
                }
            }
        })();
        match &result {
            Ok(handle) => last = Some((index, handle.clone())),
            Err(_) => frames = None,
        }
        let _ = reply.send(result);
    }
}

#[derive(Clone, Debug)]
pub struct Ready {
    pub allocation: Allocation,
    frames: Arc<Frames>,
    index: usize,
    since: Instant,
}

impl Ready {
    pub fn first(frames: Arc<Frames>) -> Task<Result<Self, String>> {
        Self::upload(frames, 0, Instant::now())
    }

    pub fn animated(&self) -> bool {
        self.frames.delays.len() > 1
    }

    pub fn resume(&self) -> Task<Result<Self, String>> {
        self.next(Instant::now())
    }

    pub fn present(
        mut self,
        current: Option<&Allocation>,
    ) -> (Option<Self>, Task<Result<Self, String>>) {
        let now = Instant::now();
        if let Some(current) = current {
            let delays = &self.frames.delays;
            if now >= self.since + delays[self.index] {
                let cycle: Duration = delays.iter().sum();
                let lag = now - self.since;
                self.since = now - Duration::from_nanos((lag.as_nanos() % cycle.as_nanos()) as u64);
                let mut index = self.index;
                while self.since + delays[index] <= now {
                    self.since += delays[index];
                    index = (index + 1) % delays.len();
                }
                if index != self.index {
                    if !matches!(&self.frames.source, Source::Cached(handles) if handles[index].id() == current.handle().id())
                    {
                        return (None, Self::upload(self.frames, index, now));
                    }
                    self.index = index;
                    self.allocation = current.clone();
                }
            }
        } else {
            self.since = now;
        }
        let next = self.next(self.since);
        (Some(self), next)
    }

    fn next(&self, since: Instant) -> Task<Result<Self, String>> {
        if !self.animated() {
            return Task::none();
        }
        let due = since + self.frames.delays[self.index];
        let index = (self.index + 1) % self.frames.delays.len();
        Self::upload(self.frames.clone(), index, due)
    }

    fn upload(frames: Arc<Frames>, index: usize, due: Instant) -> Task<Result<Self, String>> {
        let source = frames.clone();
        Task::future(async move { source.handle(index).await.map_err(|e| format!("{e:#}")) })
            .and_then(|handle| allocate(handle).map_err(|error| error.to_string()))
            .and_then(move |allocation| {
                let now = Instant::now();
                let ready = Self {
                    allocation,
                    frames: frames.clone(),
                    index,
                    since: due.max(now),
                };
                if due > now {
                    Task::perform(tokio::time::sleep_until(due), move |()| Ok(ready))
                } else {
                    Task::done(Ok(ready))
                }
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn streamed_playback_can_rewind_and_reports_a_late_decode_error() {
        let mut bytes = b"GIF89a\x01\0\x01\0\x80\0\0\0\0\0\xff\xff\xff".to_vec();
        let descriptor = b"\x2c\0\0\0\0\x01\0\x01\0\0\x02";
        for data in [b"\x02\x44\x01\0", b"\x02\x4c\x01\0", b"\x02\xff\xff\0"] {
            bytes.extend_from_slice(descriptor);
            bytes.extend_from_slice(data);
        }
        bytes.push(0x3b);
        let info = media::gif_info(&bytes, &Default::default()).unwrap();
        assert_eq!(info.delays.len(), 3);
        let frames = Frames::streamed(Arc::new(bytes), info.delays, info.longest_side).unwrap();
        frames.handle(0).await.unwrap();
        let prefetched = frames.handle(1).await.unwrap();
        assert_eq!(frames.handle(1).await.unwrap().id(), prefetched.id());
        frames.handle(0).await.unwrap();
        assert!(frames.handle(2).await.is_err());
        frames.handle(0).await.unwrap();
    }
}
