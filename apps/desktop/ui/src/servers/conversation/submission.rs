//! Shared admission and retry handling for messages and artifact edits.
use super::{Context, Servers, Uuid};
use anyhow::Result;

impl Servers {
    pub(in crate::servers) fn pending_request(&self, server: &str, chat: Uuid) -> Option<Uuid> {
        self.profiles
            .pending_requests
            .get(server)?
            .get(&chat)
            .copied()
    }

    fn begin_submission(&mut self, server: &str, chat: Uuid, model: Option<&str>) -> Result<Uuid> {
        if let Some(request) = self.pending_request(server, chat) {
            return Ok(request);
        }
        let request = Uuid::new_v4();
        let mut next = self.profiles.clone();
        // Pin the effective model with the key so retries send the same payload.
        if let Some(model) = model {
            anyhow::ensure!(
                self.chat_models.iter().any(|available| available == model),
                "The selected model is unavailable on this server. Choose another model."
            );
            next.chat_models
                .entry(server.to_owned())
                .or_default()
                .insert(chat, model.to_owned());
        }
        next.pending_requests
            .entry(server.to_owned())
            .or_default()
            .insert(chat, request);
        self.save_profiles(next)?;
        Ok(request)
    }

    pub(in crate::servers) fn submit_prompt(
        &mut self,
        prompt: String,
        cx: &mut Context<Self>,
    ) -> Option<Uuid> {
        if !self.can_send() || prompt.is_empty() {
            return None;
        }
        let key = self.draft_key()?;
        let chat = key.1;
        let client = self.client.clone()?;
        let model = self.selected_model(chat).map(str::to_owned);
        let request = match self.begin_submission(&key.0, chat, model.as_deref()) {
            Ok(request) => request,
            Err(error) => {
                self.config_error = Some(error.to_string());
                cx.notify();
                return None;
            }
        };
        let replace_paused = self
            .active_root()
            .filter(|r| r.status == "paused")
            .map(|r| r.run_id);
        let inspected_at_send = self.run;
        let draft = self
            .conversation
            .drafts
            .get_mut(&key)
            .expect("selected chat has a draft");
        draft.sending = true;
        draft.error = None;
        self.conversation.transcript.follow_latest();
        let post = self.runtime.spawn(async move {
            client
                .send_prompt(chat, request, &prompt, model.as_deref(), replace_paused)
                .await
        });
        cx.spawn(async move |view, cx| {
            let result = post.await.map_err(anyhow::Error::from).and_then(|v| v);
            let _ = view.update(cx, |s, cx| {
                s.prompt_posted(&key, request, inspected_at_send, result, cx);
            });
        })
        .detach();
        cx.notify();
        Some(request)
    }

    fn prompt_posted(
        &mut self,
        key: &(String, Uuid),
        request: Uuid,
        inspected_at_send: Option<i64>,
        result: Result<i64>,
        cx: &mut Context<Self>,
    ) {
        // A snapshot may have confirmed this send or deleted the chat during the POST.
        if self.pending_request(&key.0, key.1) != Some(request) {
            return;
        }
        let visible = self.active.url == key.0 && self.chat == Some(key.1);
        let Some(draft) = self.conversation.drafts.get_mut(key) else {
            return;
        };
        match result {
            Ok(run) if visible && self.run == inspected_at_send => {
                self.run = Some(run);
                self.events.clear();
                self.remember_chat(None);
                self.watch(cx);
            }
            Ok(_) => draft.sending = false,
            Err(error) => {
                draft.sending = false;
                draft.error = Some(format!("{error:#}"));
                // A timeout might follow a successful admission. Keep its retry key.
                if matches!(
                    error
                        .downcast_ref::<reqwest::Error>()
                        .and_then(reqwest::Error::status),
                    Some(reqwest::StatusCode::BAD_REQUEST | reqwest::StatusCode::CONFLICT)
                ) {
                    self.resolve_submission(&key.0, key.1, None);
                }
            }
        }
        cx.notify();
    }

    pub(super) fn confirm_submission(&mut self, server: &str, chat: Uuid, cx: &mut Context<Self>) {
        let Some(request) = self.pending_request(server, chat) else {
            return;
        };
        let key = request.to_string();
        let Some(accepted) = self.runs.iter().find(|r| r.run_key == key) else {
            return;
        };
        let accepted_id = accepted.run_id;
        if let Some(draft) = self.conversation.drafts.get_mut(&(server.to_owned(), chat)) {
            if draft.input.read(cx).text().trim() == accepted.task {
                draft.input.update(cx, |input, cx| {
                    input.reset();
                    cx.notify();
                });
            }
            draft.sending = false;
            draft.error = None;
        }
        self.resolve_submission(server, chat, Some(accepted_id));
        if self
            .profiles
            .locations
            .get(server)
            .and_then(|l| l.inspected_child)
            .is_none()
        {
            self.follow_run(Some(accepted_id), cx);
        }
    }

    fn resolve_submission(&mut self, server: &str, chat: Uuid, accepted_run: Option<i64>) {
        self.profiles.remove_pending_request(server, chat);
        if self.active.url == server
            && self.chat == Some(chat)
            && let Some(review) = &mut self.review
        {
            review.resolve_submission(accepted_run);
        }
        self.persist_current_profiles();
    }
}
