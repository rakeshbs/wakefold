//! Short model-written titles for the saved chat list.

use std::collections::BTreeSet;
use std::num::NonZeroUsize;
use std::path::Path;
use std::time::Duration;

use wakefold::{
    CancellationToken, ChatId, Message, ModelRequest, Provider, WorkspaceStore, WorkspaceWriter,
};

use crate::DaemonError;

const INSTRUCTIONS: &str = "Write a title of two to six words for a chat that starts with \
the user's request below. Correct any spelling mistakes. Reply with the title only, \
without quotes or a final period.";
/// Longest request text sent to the model; the start says what a chat is about.
const REQUEST_CHARS: usize = 600;
const TITLE_CHARS: usize = 60;
const BATCH: NonZeroUsize = NonZeroUsize::new(5).unwrap();
const INTERVAL: Duration = Duration::from_secs(2);

/// Title started chats until `stop` is cancelled. A chat whose title request
/// fails keeps showing its first request until the daemon restarts.
pub(crate) async fn run(
    state: &Path,
    writer: &WorkspaceWriter,
    provider: &dyn Provider,
    stop: &CancellationToken,
) -> Result<(), DaemonError> {
    let mut failed = BTreeSet::new();
    let store = WorkspaceStore::open_read_only(state)?;
    while !stop.is_cancelled() {
        tokio::select! {
            () = stop.cancelled() => break,
            result = name_untitled(&store, writer, provider, &mut failed) => result?,
        }
        tokio::select! {
            () = stop.cancelled() => break,
            () = tokio::time::sleep(INTERVAL) => {}
        }
    }
    Ok(())
}

/// Title up to one batch of chats, skipping those that already failed.
pub(crate) async fn name_untitled(
    store: &WorkspaceStore,
    writer: &WorkspaceWriter,
    provider: &dyn Provider,
    failed: &mut BTreeSet<ChatId>,
) -> Result<(), DaemonError> {
    let limit = BATCH.saturating_add(failed.len());
    for chat in store.untitled_chats(limit)? {
        if failed.contains(&chat.chat_id) {
            continue;
        }
        match write_title(provider, &chat.request).await {
            Some(title) => {
                writer
                    .submit(move |store| {
                        store.set_chat_title(chat.chat_id, &title)?;
                        Ok::<_, DaemonError>(())
                    })
                    .await?
            }
            None => {
                tracing::warn!(chat_id = %chat.chat_id, "could not write a chat title");
                failed.insert(chat.chat_id);
            }
        }
    }
    Ok(())
}

async fn write_title(provider: &dyn Provider, request: &str) -> Option<String> {
    let request: String = request.chars().take(REQUEST_CHARS).collect();
    let messages = [
        Message::Developer(INSTRUCTIONS.into()),
        Message::User(request),
    ];
    let response = provider
        .complete_response(ModelRequest::new(&messages, &[]))
        .await
        .map_err(|error| tracing::warn!(%error, "chat title request failed"))
        .ok()?;
    clean(response.text()?)
}

/// Keep the first line, without wrapping quotes or a final period.
fn clean(raw: &str) -> Option<String> {
    let line = raw.lines().map(str::trim).find(|l| !l.is_empty())?;
    let line = line
        .trim_matches(|c: char| matches!(c, '"' | '\'' | '“' | '”' | '*'))
        .trim_end_matches('.')
        .trim();
    let title: String = line.chars().take(TITLE_CHARS).collect();
    (!title.is_empty()).then_some(title)
}

#[cfg(test)]
mod tests {
    use super::*;
    use async_trait::async_trait;
    use std::sync::Mutex;
    use wakefold::{ModelResponse, ProviderError};

    struct Titler(Mutex<Vec<String>>);

    #[async_trait]
    impl Provider for Titler {
        async fn complete_response(
            &self,
            request: ModelRequest<'_>,
        ) -> Result<ModelResponse, ProviderError> {
            let [Message::Developer(_), Message::User(text)] = request.messages else {
                panic!("unexpected title request: {:?}", request.messages);
            };
            self.0.lock().unwrap().push(text.clone());
            if text.contains("fail") {
                return Err(ProviderError::new("offline"));
            }
            Ok(ModelResponse::Final(
                "\"Generate a Python report.\"\n".into(),
            ))
        }
    }

    fn start(store: &mut WorkspaceStore, prompt: &str) -> ChatId {
        // Queuing records the request as the run's first event.
        let chat = ChatId::new_v4();
        let defaults: wakefold::AgentSettings = serde_json::from_value(
            serde_json::json!({"model":"titles","max_model_turns":1,"token_budget":1}),
        )
        .unwrap();
        store
            .queue_chat_turn(chat, "first", prompt, &defaults, None)
            .unwrap();
        chat
    }

    #[tokio::test]
    async fn written_titles_replace_requests_and_failures_are_not_retried() {
        let state = tempfile::tempdir().unwrap();
        let mut store = WorkspaceStore::open(state.path()).unwrap();
        let named = start(&mut store, "genearate a report about python");
        let offline = start(&mut store, "please fail");
        drop(store);
        let writer = WorkspaceWriter::open(state.path()).unwrap();
        let store = WorkspaceStore::open_read_only(state.path()).unwrap();
        let provider = Titler(Mutex::default());
        let mut failed = BTreeSet::new();
        name_untitled(&store, &writer, &provider, &mut failed)
            .await
            .unwrap();
        name_untitled(&store, &writer, &provider, &mut failed)
            .await
            .unwrap();

        let titles: BTreeSet<_> = store
            .saved_chats(None, BATCH)
            .unwrap()
            .into_iter()
            .map(|c| (c.chat_id, c.title.unwrap()))
            .collect();
        assert_eq!(
            titles,
            BTreeSet::from([
                (named, "Generate a Python report".to_owned()),
                (offline, "please fail".to_owned()),
            ])
        );
        assert_eq!(failed, BTreeSet::from([offline]));
        // Each chat was asked about once.
        assert_eq!(provider.0.lock().unwrap().len(), 2);
    }

    #[test]
    fn titles_keep_the_first_line_without_quotes() {
        assert_eq!(
            clean("  \n“Trip plan.”\nmore").as_deref(),
            Some("Trip plan")
        );
        assert_eq!(clean("\"\""), None);
        assert_eq!(clean(&"a".repeat(90)).unwrap().len(), TITLE_CHARS);
    }
}
