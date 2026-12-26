use super::*;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Kind {
    Question(String),
    Finished,
    Failed,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Event {
    pub id: u64,
    pub session_id: String,
    pub title: String,
    pub kind: Kind,
}

#[derive(Default)]
struct Alerts {
    question: Option<Event>,
    terminal: Option<Event>,
}
impl Alerts {
    fn slot(&mut self, kind: &Kind) -> &mut Option<Event> {
        match kind {
            Kind::Question(_) => &mut self.question,
            Kind::Finished | Kind::Failed => &mut self.terminal,
        }
    }
    fn is_current(&self, event: &Event) -> bool {
        let slot = match event.kind {
            Kind::Question(_) => &self.question,
            Kind::Finished | Kind::Failed => &self.terminal,
        };
        slot.as_ref() == Some(event)
    }
}

#[derive(Default)]
struct State {
    serial: u64,
    pending: Vec<Event>,
    current: HashMap<String, Alerts>,
}

#[derive(Default)]
pub(super) struct Notifications(Mutex<State>);
impl Notifications {
    pub(super) fn publish(&self, session: &Session, kind: Kind) {
        let mut state = self.0.lock().expect("notifications");
        state.serial += 1;
        let event = Event {
            id: state.serial,
            session_id: session.id.clone(),
            title: session.title.clone(),
            kind,
        };
        let question = matches!(event.kind, Kind::Question(_));
        state.pending.retain(|e| {
            e.session_id != event.session_id || matches!(e.kind, Kind::Question(_)) != question
        });
        *state
            .current
            .entry(session.id.clone())
            .or_default()
            .slot(&event.kind) = Some(event.clone());
        state.pending.push(event);
    }
    pub(super) fn clear(&self, session: &str) {
        self.0
            .lock()
            .expect("notifications")
            .current
            .remove(session);
    }
    fn clear_slot(&self, session: &str, question: bool) {
        let mut state = self.0.lock().expect("notifications");
        if let Some(alerts) = state.current.get_mut(session) {
            if question {
                alerts.question = None;
            } else {
                alerts.terminal = None;
            }
            if alerts.question.is_none() && alerts.terminal.is_none() {
                state.current.remove(session);
            }
        }
    }
    pub(super) fn clear_terminal(&self, session: &str) {
        self.clear_slot(session, false);
    }
    pub(super) fn clear_question(&self, session: &str) {
        self.clear_slot(session, true);
    }
}
impl Harness {
    pub fn take_notifications(&self) -> Vec<Event> {
        let mut state = self.notifications.0.lock().expect("notifications");
        let pending = std::mem::take(&mut state.pending);
        pending
            .into_iter()
            .filter(|e| {
                state
                    .current
                    .get(&e.session_id)
                    .is_some_and(|alerts| alerts.is_current(e))
            })
            .collect()
    }
    pub fn notification_is_current(&self, event: &Event) -> bool {
        self.notifications
            .0
            .lock()
            .expect("notifications")
            .current
            .get(&event.session_id)
            .is_some_and(|alerts| alerts.is_current(event))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn terminal_notifications_are_live_once_and_survive_eviction_not_restart() {
        let dir = tempfile::tempdir().unwrap();
        let store = crate::test_support::authenticated_store(dir.path().into());
        let (url, mut requests, server) = crate::test_support::gated_server().await;
        let h =
            Harness::with_provider(store.clone(), vec![], Provider::fixture(store.clone(), url))
                .unwrap();
        let mut session = Session::new(dir.path().into(), &Settings::default());
        session.title = "Asymmetric session λ".into();
        let id = session.id.clone();
        let c = h.insert(session);
        h.send(&id, "first", "Work".into(), Settings::default())
            .unwrap();
        let (_, reply) = requests.recv().await.unwrap();
        h.edit(&id, |s| s.updated = 77).unwrap();
        let completed_after = crate::store::now();
        reply.send((200, crate::test_support::completed(json!([{"type":"message","id":"final","phase":"final_answer","content":[{"type":"output_text","text":"Private response, not notification content"}]}])))).unwrap();
        crate::test_support::until(h.subscribe(), || !c.is_executing()).await;
        let completed_at = c.snapshot().updated;
        assert!((completed_after..=crate::store::now()).contains(&completed_at));
        assert_eq!(h.summaries()[0].updated, completed_at);
        let events = h.take_notifications();
        assert_eq!(events.len(), 1);
        let done = &events[0];
        assert_eq!(done.kind, Kind::Finished);
        assert_eq!(done.title, "Asymmetric session λ");
        assert_eq!(done.session_id, id);
        assert!(c.snapshot().unchecked_completion);
        assert!(h.summaries()[0].unchecked_completion);
        assert!(h.take_notifications().is_empty());
        h.evict_inactive().unwrap();
        assert!(h.get(&id).is_none());
        assert!(store.load_session(&id).unwrap().unchecked_completion);
        assert_eq!(store.load_session(&id).unwrap().updated, completed_at);
        let restarted = Harness::new(store.clone(), store.load().unwrap().1).unwrap();
        assert!(restarted.summaries()[0].unchecked_completion);
        assert!(restarted.load(&id).unwrap().snapshot().unchecked_completion);
        assert!(h.notification_is_current(done));
        h.send(&id, "second", "More work".into(), Settings::default())
            .unwrap();
        assert!(!h.notification_is_current(done));
        assert!(!h.get(&id).unwrap().snapshot().unchecked_completion);
        assert!(!store.load_session(&id).unwrap().unchecked_completion);
        let (_, reply) = requests.recv().await.unwrap();
        h.edit(&id, |s| s.updated = 88).unwrap();
        reply.send((400, "Private provider error".into())).unwrap();
        crate::test_support::until(h.subscribe(), || !h.get(&id).unwrap().is_executing()).await;
        assert_eq!(h.get(&id).unwrap().snapshot().updated, 88);
        let errors = h.take_notifications();
        assert_eq!(errors.len(), 1);
        assert_eq!(errors[0].kind, Kind::Failed);
        assert_ne!(errors[0].id, done.id);
        assert!(h.get(&id).unwrap().snapshot().needs_attention);
        assert!(!h.get(&id).unwrap().snapshot().unchecked_completion);
        server.abort();
        let restarted = Harness::new(store.clone(), store.load().unwrap().1).unwrap();
        restarted.load(&id).unwrap();
        assert!(restarted.take_notifications().is_empty());
        h.evict_inactive().unwrap();
        h.remove(&id).unwrap();
        assert!(!h.notification_is_current(&errors[0]));
    }

    #[test]
    fn a_terminal_alert_never_replaces_a_pending_question() {
        let notifications = Notifications::default();
        let session = Session::new(std::env::temp_dir(), &Settings::default());
        notifications.publish(&session, Kind::Question("q".into()));
        notifications.publish(&session, Kind::Failed);
        notifications.publish(&session, Kind::Finished);
        let state = notifications.0.lock().unwrap();
        assert_eq!(
            state.pending.len(),
            2,
            "one question and the latest terminal alert"
        );
        assert!(
            state
                .pending
                .iter()
                .all(|e| state.current[&session.id].is_current(e))
        );
        drop(state);
        notifications.clear_terminal(&session.id);
        let state = notifications.0.lock().unwrap();
        assert!(state.current[&session.id].question.is_some());
        assert!(state.current[&session.id].terminal.is_none());
    }

    #[test]
    fn questionnaires_notify_only_when_the_request_reaches_the_front() {
        let dir = tempfile::tempdir().unwrap();
        let h = Harness::new(Store::open(dir.path().into()).unwrap(), vec![]).unwrap();
        let c = h.insert(Session::new(dir.path().into(), &Settings::default()));
        c.code.exec("for (const id of ['first','second']) text(await tools.ask_user_async({questions:[{id,question:id,kind:'text'}]}));", "post", &CancellationToken::new()).unwrap();
        let requests = c.snapshot().async_questions;
        assert_eq!(requests.len(), 2);
        for request in requests {
            let [event]: [Event; 1] = h.take_notifications().try_into().unwrap();
            assert_eq!(event.kind, Kind::Question(request.id.clone()));
            h.dismiss_question(&c.id, &request.id).unwrap();
            assert!(!h.notification_is_current(&event));
        }
        assert!(h.take_notifications().is_empty());
    }
}
