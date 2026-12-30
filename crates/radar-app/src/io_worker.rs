use crate::ui::Message;
use iced::Task;
use iced::futures::{StreamExt, channel::mpsc, future::BoxFuture};
use std::{
    cell::RefCell,
    collections::{HashMap, HashSet},
};
use tokio::sync::{oneshot, watch};

#[derive(Clone, Hash, PartialEq, Eq)]
pub enum Lane {
    Family(String),
    NewDraft,
    Notes,
    NoteImages(std::path::PathBuf),
    Catalog,
    ApiKey,
    Maintenance,
    TranscriptMigration,
}

#[derive(Default)]
struct Order {
    lanes: HashMap<Lane, watch::Receiver<()>>,
    barrier: Option<watch::Receiver<()>>,
}

pub struct Worker {
    sender: mpsc::UnboundedSender<BoxFuture<'static, ()>>,
    order: RefCell<Order>,
}
impl Worker {
    pub fn new() -> Self {
        let (sender, receiver) = mpsc::unbounded::<BoxFuture<'static, ()>>();
        std::thread::Builder::new()
            .name("radar-ui-storage".into())
            .spawn(move || {
                tokio::runtime::Builder::new_current_thread()
                    .build()
                    .expect("storage scheduler")
                    .block_on(receiver.for_each_concurrent(None, |job| job));
            })
            .expect("start storage worker");
        Self {
            sender,
            order: RefCell::default(),
        }
    }

    pub fn run_in(
        &self,
        lanes: impl IntoIterator<Item = Lane>,
        job: impl FnOnce() -> Message + Send + 'static,
    ) -> Task<Message> {
        self.schedule(Some(lanes.into_iter().collect()), job)
    }

    pub fn run(&self, job: impl FnOnce() -> Message + Send + 'static) -> Task<Message> {
        self.schedule(None, job)
    }

    fn schedule(
        &self,
        lanes: Option<HashSet<Lane>>,
        job: impl FnOnce() -> Message + Send + 'static,
    ) -> Task<Message> {
        let (done, tail) = watch::channel(());
        let mut order = self.order.borrow_mut();
        order.lanes.retain(|_, r| r.has_changed().is_ok());
        let mut before: Vec<_> = order.barrier.iter().cloned().collect();
        if let Some(lanes) = lanes {
            before.extend(
                lanes
                    .into_iter()
                    .filter_map(|lane| order.lanes.insert(lane, tail.clone())),
            );
        } else {
            before.extend(order.lanes.drain().map(|(_, r)| r));
            order.barrier = Some(tail);
        }
        let (reply, result) = oneshot::channel();
        self.sender
            .unbounded_send(Box::pin(async move {
                for mut prior in before {
                    let _ = prior.changed().await;
                }
                let result = tokio::task::spawn_blocking(job).await.unwrap_or_else(|e| {
                    Message::External(Err(format!("Storage operation did not finish normally: {e}. Check saved state before retrying; the operation was not replayed.")))
                });
                let _ = reply.send(result);
                drop(done);
            }))
            .expect("storage scheduler alive");
        Task::future(async move { result.await.expect("storage job completes") })
    }
}
