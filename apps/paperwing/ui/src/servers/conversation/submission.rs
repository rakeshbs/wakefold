//! Shared admission and retry handling for messages and artifact edits.
use super::attachments::Transfer;
use super::{Context, Servers, Uuid};
use crate::connection::{Daemon, PromptOptions, uploads::Progress};
use crate::profiles::{PendingSend, SendKind};
use anyhow::Result;
use reqwest::StatusCode;
use wakefold_chat_ui::UploadFile;

struct Post {
    key: (String, Uuid),
    client: Daemon,
    request: Uuid,
    prompt: String,
    options: PromptOptions,
}

impl PendingSend {
    fn kind(&self) -> SendKind {
        match self {
            Self::NewTurn(_) => SendKind::Message,
            Self::WithOptions { kind, .. } => *kind,
        }
    }

    fn request(&self) -> Uuid {
        match self {
            Self::NewTurn(request) | Self::WithOptions { request, .. } => *request,
        }
    }
}

impl Servers {
    fn pending_send(&self, server: &str, chat: Uuid) -> Option<&PendingSend> {
        self.profiles.pending_requests.get(server)?.get(&chat)
    }

    pub(in crate::servers) fn pending_request(&self, server: &str, chat: Uuid) -> Option<Uuid> {
        self.pending_send(server, chat).map(PendingSend::request)
    }

    pub(in crate::servers) fn pending_kind(&self) -> Option<SendKind> {
        self.pending_send(&self.active.url, self.chat?)
            .map(PendingSend::kind)
    }

    // A fresh snapshot confirms accepted keys before the composer becomes available.
    // A review with its notes still in memory can be retried in the artifact instead.
    pub(super) fn review_without_notes(&self) -> Option<Uuid> {
        if !self.composer_ready() || self.reviewing_submission() {
            return None;
        }
        self.pending_send(&self.active.url, self.chat?)
            .filter(|pending| pending.kind() == SendKind::Review)
            .map(PendingSend::request)
    }

    pub(super) fn discard_pending_review(&mut self, request: Uuid, cx: &mut Context<Self>) {
        if self.review_without_notes() != Some(request) {
            return;
        }
        let Some(chat) = self.chat else { return };
        let mut next = self.profiles.clone();
        next.remove_pending_request(&self.active.url, chat);
        if let Err(error) = self.save_profiles(next) {
            self.config_error = Some(error.to_string());
        }
        cx.notify();
    }

    fn begin_submission(
        &mut self,
        server: &str,
        chat: Uuid,
        kind: SendKind,
        model: Option<&str>,
    ) -> Result<PendingSend> {
        if let Some(pending) = self.pending_send(server, chat) {
            anyhow::ensure!(pending.kind() == kind, "Resolve the previous send first.");
            return Ok(pending.clone());
        }
        let request = Uuid::new_v4();
        let replace_paused = self
            .active_root()
            .filter(|r| r.status == "paused")
            .map(|r| r.run_id);
        // The daemon fixes the zone on the first turn. Keep it with the
        // request key across retries and omit it on existing chats.
        let first_turn = self.runs.is_empty()
            && !self
                .chats
                .iter()
                .any(|c| c.chat_id == chat && c.latest_run_id.is_some());
        let pending = match (kind, replace_paused) {
            (SendKind::Message, None) if !first_turn => PendingSend::NewTurn(request),
            _ => PendingSend::WithOptions {
                request,
                kind,
                replace_paused,
                time_zone: first_turn.then(wakefold_chat_ui::schedules::local_zone),
            },
        };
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
            .insert(chat, pending.clone());
        self.save_profiles(next)?;
        Ok(pending)
    }

    pub(in crate::servers) fn submit_prompt(
        &mut self,
        kind: SendKind,
        prompt: String,
        cx: &mut Context<Self>,
    ) -> Option<Uuid> {
        if !self.can_send() || prompt.is_empty() {
            return None;
        }
        let key = self.draft_key()?;
        let kind = if kind == SendKind::Message && !self.current_draft()?.files.is_empty() {
            SendKind::Attachments
        } else {
            kind
        };
        let chat = key.1;
        let client = self.client.clone()?;
        let model = self.selected_model(chat).map(str::to_owned);
        let retrying = self.pending_send(&key.0, chat).is_some();
        let pending = match self.begin_submission(&key.0, chat, kind, model.as_deref()) {
            Ok(pending) => pending,
            Err(error) => {
                self.config_error = Some(error.to_string());
                cx.notify();
                return None;
            }
        };
        let request = pending.request();
        let (replace_paused, time_zone) = match pending {
            PendingSend::NewTurn(_) => (None, None),
            PendingSend::WithOptions {
                replace_paused,
                time_zone,
                ..
            } => (replace_paused, time_zone),
        };
        let draft = self
            .conversation
            .drafts
            .get_mut(&key)
            .expect("selected chat has a draft");
        draft.sending = true;
        draft.error = None;
        self.conversation.transcript.follow_latest();
        let post = Post {
            key,
            client,
            request,
            prompt,
            options: PromptOptions {
                model,
                replace_paused,
                time_zone,
            },
        };
        if kind == SendKind::Attachments {
            let (progress, mut updates) = tokio::sync::watch::channel(Progress::Checking(0));
            let files = draft.files.clone();
            let client = post.client.clone();
            let upload = self
                .runtime
                .spawn(async move { client.upload(chat, request, files, progress).await });
            draft.transfer = Some(Transfer {
                progress: Progress::Checking(0),
                abort: upload.abort_handle(),
            });
            cx.spawn(async move |view, cx| {
                while updates.changed().await.is_ok() {
                    let progress = *updates.borrow_and_update();
                    let _ = view.update(cx, |s, cx| {
                        if s.pending_request(&post.key.0, chat) == Some(request)
                            && let Some(draft) = s.conversation.drafts.get_mut(&post.key)
                            && let Some(transfer) = &mut draft.transfer
                        {
                            transfer.progress = progress;
                            cx.notify();
                        }
                    });
                }
                let result = upload.await.map_err(anyhow::Error::from).and_then(|v| v);
                let _ = view.update(cx, |s, cx| {
                    // Cancellation and admission are serialized on the UI thread.
                    if s.pending_request(&post.key.0, chat) != Some(request) {
                        return;
                    }
                    let Some(draft) = s.conversation.drafts.get_mut(&post.key) else {
                        return;
                    };
                    draft.transfer = None;
                    match result {
                        Ok(files) => s.post_submission(post, files, cx),
                        Err(error) => {
                            // A local validation error never starts a turn. Keep the
                            // selection editable without requiring a discarded retry.
                            let local = error.downcast_ref::<reqwest::Error>().is_none();
                            s.prompt_posted(&post.key, request, Err(error), cx);
                            if local && !retrying {
                                s.resolve_submission(&post.key.0, chat, None);
                            }
                        }
                    }
                    cx.notify();
                });
            })
            .detach();
        } else {
            self.post_submission(post, Vec::new(), cx);
        }
        cx.notify();
        Some(request)
    }

    fn post_submission(&self, post: Post, files: Vec<UploadFile>, cx: &mut Context<Self>) {
        let Post {
            key,
            client,
            request,
            prompt,
            options,
        } = post;
        let chat = key.1;
        let post = self.runtime.spawn(async move {
            client
                .send_prompt(chat, request, &prompt, options, &files)
                .await
        });
        cx.spawn(async move |view, cx| {
            let result = post.await.map_err(anyhow::Error::from).and_then(|v| v);
            let _ = view.update(cx, |s, cx| {
                s.prompt_posted(&key, request, result, cx);
            });
        })
        .detach();
    }

    pub(super) fn cancel_attachments(&mut self, cx: &mut Context<Self>) {
        let Some((server, chat)) = self.draft_key() else {
            return;
        };
        let Some(request) = self
            .pending_send(&server, chat)
            .filter(|p| p.kind() == SendKind::Attachments)
            .map(PendingSend::request)
        else {
            return;
        };
        let Some(draft) = self.conversation.draft_mut(Some((server.clone(), chat))) else {
            return;
        };
        if draft.sending && draft.transfer.is_none() {
            return;
        }
        draft.transfer = None;
        draft.sending = false;
        draft.error = None;
        self.resolve_submission(&server, chat, None);
        if let Some(client) = self.client.clone() {
            self.runtime.spawn(async move {
                let _ = client.cancel_upload(chat, request).await;
            });
        }
        cx.notify();
    }

    fn prompt_posted(
        &mut self,
        key: &(String, Uuid),
        request: Uuid,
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
            Ok(run) if visible => {
                // Refresh the chat for confirmation without closing an inspection.
                if self.inspected_run().is_some() || self.run == Some(run) {
                    self.watch(cx);
                } else {
                    self.follow_run(Some(run), cx);
                }
            }
            Ok(_) => draft.sending = false,
            Err(error) => {
                draft.sending = false;
                let status = error
                    .downcast_ref::<reqwest::Error>()
                    .and_then(reqwest::Error::status);
                draft.error = Some(
                    if status == Some(StatusCode::PAYLOAD_TOO_LARGE) && draft.files.is_empty() {
                        "Request too large. Shorten your message or review notes and try again."
                            .into()
                    } else {
                        format!("{error:#}")
                    },
                );
                // A timeout might follow a successful admission. Keep its retry key.
                if matches!(
                    status,
                    Some(
                        StatusCode::BAD_REQUEST
                            | StatusCode::CONFLICT
                            | StatusCode::PAYLOAD_TOO_LARGE
                    )
                ) {
                    self.resolve_submission(&key.0, key.1, None);
                }
            }
        }
        cx.notify();
    }

    pub(super) fn confirm_submission(&mut self, server: &str, chat: Uuid, cx: &mut Context<Self>) {
        let Some(pending) = self.pending_send(server, chat) else {
            return;
        };
        let key = pending.request().to_string();
        let kind = pending.kind();
        let Some(accepted) = self.runs.iter().find(|r| r.run_key == key) else {
            return;
        };
        let accepted_id = accepted.run_id;
        if let Some(draft) = self.conversation.drafts.get_mut(&(server.to_owned(), chat)) {
            if kind == SendKind::Attachments {
                draft.transfer = None;
                draft.files.clear();
            }
            if kind != SendKind::Review && draft.input.read(cx).text().trim() == accepted.task {
                draft.input.update(cx, |input, cx| {
                    input.reset();
                    cx.notify();
                });
            }
            draft.sending = false;
            draft.error = None;
        }
        self.resolve_submission(server, chat, Some(accepted_id));
    }

    fn resolve_submission(&mut self, server: &str, chat: Uuid, accepted_run: Option<i64>) {
        self.profiles.remove_pending_request(server, chat);
        if let Some(review) = self
            .conversation
            .review_mut(Some((server.to_owned(), chat)))
        {
            review.resolve_submission(accepted_run);
        }
        self.persist_current_profiles();
    }
}
