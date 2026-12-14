//! Reconcile daemon snapshots and journal events before updating the visible chat.
use super::{Approval, Context, Event, Run, SavedChat, Servers, Status, Update, Uuid};
use crate::connection::{Activity, ArtifactRevision};
use std::collections::BTreeMap;
use wakefold_chat_ui::LiveReply;

struct SnapshotChanges {
    previous_runs: Vec<Run>,
    runs_changed: bool,
    cards_changed: bool,
    published: BTreeMap<i64, u64>,
    reconnected: bool,
    search_changed: bool,
}

impl Servers {
    pub(super) fn apply(&mut self, update: Update, cx: &mut Context<Self>) {
        match update {
            Update::Models(models) => self.chat_models = models,
            Update::Snapshot {
                chats,
                runs,
                approvals,
                artifacts,
            } => {
                let changes = self.replace_snapshot(chats, runs, approvals, artifacts);
                self.present_snapshot(changes, cx);
            }
            Update::DashboardDrafts { chat, drafts } => {
                self.apply_dashboard_drafts(chat, drafts, cx)
            }
            Update::ChatDeleted(chat) => self.chat_deleted(&self.active.url.clone(), chat, cx),
            Update::LiveReply(reply) => self.apply_live_reply(reply),
            Update::Event(event) => self.apply_event(event, cx),
            Update::Reconnecting(error) => self.status = Status::Reconnecting(error),
            Update::Attention(error) => self.status = Status::Attention(error),
        }
    }

    fn replace_snapshot(
        &mut self,
        mut chats: Vec<SavedChat>,
        runs: Vec<Run>,
        approvals: Vec<Approval>,
        artifacts: Vec<ArtifactRevision>,
    ) -> SnapshotChanges {
        let approvals_changed = self.approvals != approvals;
        let runs_changed = self.runs != runs || approvals_changed;
        let artifacts_changed = self.artifacts.revisions != artifacts;
        let published = if artifacts_changed && self.conversation.is_loaded() {
            self.artifacts.new_publications(&artifacts)
        } else {
            BTreeMap::new()
        };
        let reconnected = !matches!(self.status, Status::Connected);
        chats.sort_by_key(|chat| std::cmp::Reverse(chat.latest_run_id));
        let search_changed =
            self.history.is_some() && (reconnected || chats != self.chats || artifacts_changed);
        self.chats = chats;
        let previous_runs = std::mem::replace(&mut self.runs, runs);
        self.conversation.prune_live_reply(&self.runs);
        self.approvals = approvals;
        self.artifacts.revisions = artifacts;
        self.status = Status::Connected;
        SnapshotChanges {
            previous_runs,
            runs_changed,
            cards_changed: approvals_changed || artifacts_changed,
            published,
            reconnected,
            search_changed,
        }
    }

    fn present_snapshot(&mut self, changes: SnapshotChanges, cx: &mut Context<Self>) {
        self.update_inbox(changes.reconnected, cx);
        let previous_watch = std::mem::replace(&mut self.snapshot_watch, self.watch_version);
        if changes.runs_changed || changes.cards_changed {
            self.conversation.follow_if_near_bottom();
            self.dock.follow_child_if_near_bottom();
            self.conversation.transcript.sync(
                &changes.previous_runs,
                &self.runs,
                changes.cards_changed,
            );
        }
        if changes.runs_changed
            && self.conversation.is_loaded()
            && self.chat_visible()
            && !cx.reduce_motion()
        {
            self.conversation.agent_bars.sync(
                &changes.previous_runs,
                &self.runs,
                cx.background_executor().now(),
            );
        }
        if changes.reconnected {
            if self.home.visible {
                self.watch_live(cx);
            }
            if self.mcp.as_ref().is_some_and(|m| m.editor.is_none()) {
                self.reload_mcp(cx);
            }
            self.retry_dashboard(cx);
        }
        if self.chat.is_none() {
            // Reserve a local draft. The daemon creates the chat on its first send.
            self.chat = Some(Uuid::new_v4());
            self.remember_chat(None);
            self.watch(cx);
        }
        self.sync_conversation(cx);
        // A paused snapshot clears the draft. The same socket can suppress an
        // identical prefix on resume. A new watcher already gets the current draft.
        if changes.runs_changed
            && !changes.reconnected
            && previous_watch == self.watch_version
            && self.watched_request_resumed(&changes.previous_runs)
        {
            self.watch(cx);
        }
        // A new publication stays in the file list while the user inspects a run.
        if self.inspected_run().is_none() {
            for (&id, &revision) in &changes.published {
                self.open_publication(id, revision, cx);
            }
        }
        self.sync_google_docs(cx);
        self.sync_artifact_review(cx);
        self.reveal_search_hit(cx);
        if changes.search_changed {
            self.refresh_search(cx);
        }
        if changes.runs_changed {
            self.sync_children(cx);
        }
        self.react(!changes.published.is_empty(), cx);
    }

    fn watched_request_resumed(&self, previous: &[Run]) -> bool {
        let Some(id) = self.run else { return false };
        previous
            .iter()
            .any(|run| run.run_id == id && run.status == "paused")
            && self.runs.iter().any(|run| {
                run.run_id == id
                    && run.status == "runnable"
                    && run.latest_event == "model_call_requested"
            })
    }

    fn apply_live_reply(&mut self, reply: LiveReply) {
        if self.run != Some(reply.run_id) {
            return;
        }
        let Some(run) = self.runs.iter().find(|run| run.run_id == reply.run_id) else {
            return;
        };
        if reply.live_reply.as_ref().is_some_and(|draft| {
            run.status != "runnable"
                || run.latest_event != "model_call_requested"
                || run.latest_sequence != draft.request_sequence
        }) {
            return;
        }
        if self
            .conversation
            .set_live_reply(reply.run_id, reply.live_reply)
        {
            self.conversation.follow_if_near_bottom();
            self.conversation
                .transcript
                .invalidate_hidden_turn(&self.runs, run.spawned_by_run_id.unwrap_or(run.run_id));
        }
    }

    fn apply_event(&mut self, event: Event, cx: &mut Context<Self>) {
        // An explicit refresh can replay events already drawn for this run.
        if self.run != Some(event.run_id)
            || self
                .events
                .back()
                .is_some_and(|last| event.sequence <= last.sequence)
        {
            return;
        }
        let id = event.run_id;
        self.conversation.follow_if_near_bottom();
        let mut child_changed = false;
        if let Some(run) = self.runs.iter_mut().find(|r| r.run_id == id) {
            let already_saved = event.sequence <= run.latest_sequence;
            child_changed = run.apply_event(&event) && run.parent_agent_id.is_some();
            let root_id = run.spawned_by_run_id.unwrap_or(run.run_id);
            // The snapshot can arrive first. Delayed events still identify the
            // individual tool calls that accepted or rejected OpenUI previews.
            self.conversation.reply_event(&event);
            if already_saved {
                self.conversation.prune_live_reply(&self.runs);
            }
            self.conversation
                .transcript
                .invalidate_hidden_turn(&self.runs, root_id);
        }
        self.dock.follow_child_if_near_bottom();
        self.dock.receive_event(&event);
        if self.events.len() >= 200 {
            self.events.pop_front();
        }
        self.events.push_back(event);
        if child_changed {
            self.refresh_child(id, cx);
        } else {
            self.react(false, cx);
        }
    }

    fn refresh_child(&mut self, id: i64, cx: &mut Context<Self>) {
        let Some(run) = self.runs.iter().find(|run| run.run_id == id) else {
            return;
        };
        if run.finished() && !cx.reduce_motion() {
            self.conversation
                .agent_bars
                .finish(id, cx.background_executor().now());
        }
        if let Some(portrait) = self.conversation.child_portraits.get(&id) {
            let intent = self.phase(run).intent(run);
            portrait.update(cx, |p, cx| p.set_intent(intent, cx));
        }
    }
}

impl Run {
    /// Append unseen activity and report whether the event advanced the run summary.
    fn apply_event(&mut self, event: &Event) -> bool {
        if self
            .activity
            .last()
            .is_none_or(|entry| entry.sequence < event.sequence)
            && let Some(entry) = Activity::from_event(event)
        {
            self.activity.push(entry);
        }
        if self.finished() || event.sequence < self.latest_sequence {
            return false;
        }
        self.latest_sequence = event.sequence;
        self.latest_event.clone_from(&event.event.kind);
        let status = match self.latest_event.as_str() {
            "wait_started" if self.status != "paused" => "waiting",
            "woken" if self.status != "paused" => "runnable",
            "run_finished" => "completed",
            "run_stopped" => "stopped",
            "run_failed" => "failed",
            _ => return true,
        };
        self.status = status.into();
        if self.finished() {
            self.outcome = event.event.data.as_str().map(str::to_owned);
        }
        true
    }
}
