use super::*;

#[derive(Default)]
pub(super) struct Predictions {
    enabled: bool,
    sessions: HashMap<String, Slot>,
}

struct Slot {
    _cancel: tokio_util::sync::DropGuard,
    ready: Option<Prediction>,
}

#[derive(Clone, Debug)]
pub struct Prediction {
    pub text: Arc<String>,
    pub cancel: CancellationToken,
}

impl Harness {
    pub fn set_predictions_enabled(&self, enabled: bool) {
        let mut predictions = self.predictions.lock().expect("predictions");
        predictions.enabled = enabled;
        if !enabled {
            predictions.sessions.clear();
        }
    }

    pub fn prediction(&self, id: &str) -> Option<Prediction> {
        let predictions = self.predictions.lock().expect("predictions");
        predictions.sessions.get(id)?.ready.clone()
    }

    pub fn clear_predictions(&self) {
        self.predictions
            .lock()
            .expect("predictions")
            .sessions
            .clear();
    }

    pub fn dismiss_prediction(&self, id: &str) {
        self.predictions
            .lock()
            .expect("predictions")
            .sessions
            .remove(id);
    }

    pub(super) fn predict_next_message(self: &Arc<Self>, session: &Session) {
        let mut predictions = self.predictions.lock().expect("predictions");
        if !predictions.enabled {
            return;
        }
        let cancel = CancellationToken::new();
        predictions.sessions.insert(
            session.id.clone(),
            Slot {
                _cancel: cancel.clone().drop_guard(),
                ready: None,
            },
        );
        drop(predictions);
        let harness = self.clone();
        let id = session.id.clone();
        let session = session.clone();
        self.runtime
            .as_ref()
            .expect("live runtime")
            .spawn(async move {
                let instructions = Self::instructions(&session);
                let result = tokio::time::timeout(
                    Duration::from_secs(30),
                    harness
                        .provider
                        .predict_next_message(session, &instructions, &cancel),
                )
                .await;
                let mut predictions = harness.predictions.lock().expect("predictions");
                if cancel.is_cancelled() {
                    return;
                }
                if let Ok(Ok(Some(text))) = result {
                    let slot = predictions
                        .sessions
                        .get_mut(&id)
                        .expect("active prediction");
                    slot.ready = Some(Prediction {
                        text: text.into(),
                        cancel,
                    });
                    drop(predictions);
                    harness.changes.send_replace(());
                } else {
                    predictions.sessions.remove(&id);
                }
            });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{authenticated_store, streaming_server, until};

    fn response(id: &str, text: &str) -> String {
        json!({"type":"response.completed","response":{
            "id":id,"status":"completed",
            "output":[{"type":"message","role":"assistant","phase":"final_answer",
                "content":[{"type":"output_text","text":text}]}],
            "usage":{"input_tokens":37,"output_tokens":11}
        }})
        .to_string()
    }

    #[tokio::test]
    async fn predictions_are_isolated_from_each_other_and_the_next_turn() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let store = authenticated_store(dir.path().into());
        let (url, mut requests, server) = streaming_server().await;
        let h =
            Harness::with_provider(store.clone(), vec![], Provider::fixture(store.clone(), url))?;
        h.set_predictions_enabled(true);
        let settings = Settings {
            model: crate::models::SOL.id.into(),
            ..Settings::default()
        };
        let start = |message: &str| {
            let mut s = Session::new(dir.path().into(), &settings);
            s.rename(message.into());
            s.effort = "high".into();
            let id = h.insert(s).id.clone();
            h.send(&id, "first", message.into(), settings.clone())
                .unwrap();
            id
        };
        let a = start("Check the parser");
        let first = requests.recv().await.unwrap();
        first.reply.send(response("answer-a", "Parser checked."))?;
        let sample_a = requests.recv().await.unwrap();
        assert!(sample_a.body.get("previous_response_id").is_none());
        for key in ["model", "tools", "reasoning", "prompt_cache_key"] {
            assert_eq!(sample_a.body[key], first.body[key]);
        }
        let input = sample_a.body["input"].as_array().unwrap();
        let prefix = first.body["input"].as_array().unwrap();
        assert!(input.starts_with(prefix));
        let [answer, update, prompt] = &input[prefix.len()..] else {
            panic!("expected answer, effort update and prediction prompt");
        };
        assert_eq!(answer["content"][0]["text"], "Parser checked.");
        assert_eq!(
            update,
            &json!({"type":"configuration_update","reasoning":{"effort":"low"}})
        );
        assert_eq!(prompt["role"], "user");
        assert!(!h.get(&a).unwrap().is_turn_active());
        h.evict_idle(&a)?;
        assert!(h.get(&a).is_none());

        let b = start("Inspect the schema");
        requests
            .recv()
            .await
            .unwrap()
            .reply
            .send(response("answer-b", "Schema inspected."))?;
        let sample_b = requests.recv().await.unwrap();
        sample_b.reply.send(response(
            "prediction-b",
            r#"{"suggestion":"Show the changes"}"#,
        ))?;
        sample_a.reply.send(response(
            "prediction-a",
            r#"{"suggestion":" Test Unicode λ "}"#,
        ))?;
        until(h.subscribe(), || {
            h.prediction(&a).is_some() && h.prediction(&b).is_some()
        })
        .await;
        let ready_a = h.prediction(&a).unwrap();
        let ready_b = h.prediction(&b).unwrap();
        assert_eq!(*ready_a.text, "Test Unicode λ");
        assert_eq!(*ready_b.text, "Show the changes");
        let saved = store.load_session(&a)?;
        assert!(saved.draft.text.is_empty());
        assert_eq!(
            saved.input.iter().collect::<Vec<_>>(),
            vec![&prefix[1], answer]
        );
        assert_eq!(saved.effort, "high");

        h.send(&b, "second", "Review indexes".into(), settings.clone())?;
        assert!(ready_b.cancel.is_cancelled());
        assert!(!ready_a.cancel.is_cancelled());
        assert!(h.prediction(&b).is_none());
        let follow_up = requests.recv().await.unwrap();
        assert_eq!(follow_up.body["previous_response_id"], "answer-b");
        assert_eq!(
            follow_up.body["input"],
            json!([{"type":"message","role":"user","content":"Review indexes"}])
        );
        follow_up.reply.send(response("answer-b2", "Reviewed."))?;
        let pending = requests.recv().await.unwrap();
        h.send(&b, "third", "Continue".into(), settings)?;
        let last = requests.recv().await.unwrap();
        assert_eq!(last.body["previous_response_id"], "answer-b2");
        pending.reply.closed().await;
        last.reply.send(response("answer-b3", "Done."))?;
        let deleting = requests.recv().await.unwrap();
        h.remove(&b)?;
        deleting.reply.closed().await;
        assert!(h.prediction(&b).is_none());
        h.set_predictions_enabled(false);
        assert!(ready_a.cancel.is_cancelled());
        assert!(h.prediction(&a).is_none());
        server.abort();
        Ok(())
    }
}
