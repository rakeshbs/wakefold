use super::*;
use gpui::component::{
    Disableable, Sizable,
    button::{Button, ButtonVariants},
    menu::{DropdownMenu, PopupMenuItem},
};

const DEFAULT_CHAT_MODEL: &str = "gpt-6-luna";

pub(super) fn model_label(id: &str) -> String {
    let Some((version, family)) = id.strip_prefix("gpt-").and_then(|id| id.rsplit_once('-')) else {
        return id.to_owned();
    };
    let family = match family {
        "sol" => "Sol",
        "luna" => "Luna",
        "astra" => "Astra",
        _ => return id.to_owned(),
    };
    format!("{family} {version}")
}

impl Servers {
    pub(super) fn selected_model(&self, chat: Uuid) -> Option<&str> {
        let saved = self
            .profiles
            .chat_models
            .get(&self.active.url)
            .and_then(|choices| choices.get(&chat))
            .map(String::as_str);
        // An unconfirmed send from an older client may have omitted the model.
        if saved.is_some() || self.pending_request(&self.active.url, chat).is_some() {
            return saved;
        }
        self.chat_models
            .iter()
            .find(|id| id.as_str() == DEFAULT_CHAT_MODEL)
            .or_else(|| self.chat_models.first())
            .map(String::as_str)
    }

    fn choose_model(&mut self, chat: Uuid, model: Option<&str>, cx: &mut Context<Self>) {
        if self.chat != Some(chat) || self.pending_request(&self.active.url, chat).is_some() {
            return;
        }
        let mut profiles = self.profiles.clone();
        if let Some(model) = model {
            if !self.chat_models.iter().any(|available| available == model) {
                return;
            }
            profiles
                .chat_models
                .entry(self.active.url.clone())
                .or_default()
                .insert(chat, model.to_owned());
        } else if let Some(models) = profiles.chat_models.get_mut(&self.active.url) {
            models.remove(&chat);
            if models.is_empty() {
                profiles.chat_models.remove(&self.active.url);
            }
        }
        self.config_error = self
            .save_profiles(profiles)
            .err()
            .map(|error| error.to_string());
        cx.notify();
    }

    pub(super) fn model_picker(&self, chat: Uuid, cx: &Context<Self>) -> Option<gpui::AnyElement> {
        let selected = self.selected_model(chat)?.to_owned();
        let trigger = Button::new("chat-model")
            .debug_selector(|| "chat-model".into())
            .ghost()
            .small()
            .compact()
            .label(model_label(&selected))
            .dropdown_caret(true)
            .tooltip("OpenAI model for the next message");
        if self.pending_request(&self.active.url, chat).is_some() {
            return Some(trigger.disabled(true).into_any_element());
        }
        let server = self.active.url.clone();
        let choices = self.chat_models.clone();
        let view = cx.weak_entity();
        Some(
            trigger
                .dropdown_menu_with_anchor(gpui::Anchor::BottomRight, move |menu, _, _| {
                    let mut menu = menu.min_w(px(180.)).label("OpenAI model");
                    // A saved selection can outlive model support on an older daemon.
                    for choice in choices
                        .iter()
                        .map(Some)
                        .chain(choices.is_empty().then_some(None))
                    {
                        let label = choice
                            .map_or_else(|| "Clear unavailable model".into(), |id| model_label(id));
                        let choice = choice.cloned();
                        let view = view.clone();
                        let server = server.clone();
                        menu = menu.item(
                            PopupMenuItem::new(label)
                                .checked(choice.as_ref() == Some(&selected))
                                .on_click(move |_, window, app| {
                                    let _ = view.update(app, |s, cx| {
                                        if s.active.url == server && s.chat == Some(chat) {
                                            s.choose_model(chat, choice.as_deref(), cx);
                                            if let Some(draft) = s.current_draft() {
                                                crate::input::focus(&draft.input, window, cx);
                                            }
                                        }
                                    });
                                }),
                        );
                    }
                    menu
                })
                .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[gpui::test]
    fn picker_remembers_the_next_model_for_each_chat(cx: &mut gpui::TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("servers.json");
        let chat = Uuid::new_v4();
        let (view, cx) = cx.add_window_view(|_, cx| {
            let mut server =
                Servers::with_settings(Runtime::new().unwrap(), Some(path.clone()), cx);
            server.load = None;
            server.select_chat(chat, cx);
            server.apply(
                Update::Models(vec!["gpt-6.2-sol".into(), "gpt-6-luna".into()]),
                cx,
            );
            server.apply(
                Update::Snapshot {
                    chats: vec![],
                    runs: vec![],
                    approvals: vec![],
                    artifacts: vec![],
                },
                cx,
            );
            server
        });
        cx.simulate_resize(gpui::size(px(1180.), px(745.)));
        cx.run_until_parked();
        cx.update(|_, app| assert_eq!(view.read(app).selected_model(chat), Some("gpt-6-luna")));
        let picker = cx.debug_bounds("chat-model").unwrap();
        cx.simulate_click(picker.center(), Default::default());
        cx.run_until_parked();
        cx.simulate_keystrokes("down enter");
        cx.run_until_parked();
        assert_eq!(
            Profiles::load(&path).unwrap().chat_models[LOCAL][&chat],
            "gpt-6.2-sol"
        );
        cx.update(|_, app| {
            view.update(app, |server, cx| {
                let other = Uuid::new_v4();
                server.select_chat(other, cx);
                assert_eq!(server.selected_model(other), Some("gpt-6-luna"));
                server.select_chat(chat, cx);
                assert_eq!(server.selected_model(chat), Some("gpt-6.2-sol"));
                server.choose_model(chat, Some("gpt-6-luna"), cx);
            })
        });
        let saved = Profiles::load(&path).unwrap();
        assert_eq!(saved.chat_models[LOCAL][&chat], "gpt-6-luna");
        assert_eq!(saved.chat_models[LOCAL].len(), 1);
    }

    #[gpui::test]
    fn default_model_is_sent_and_legacy_retries_keep_their_original_payload(
        cx: &mut gpui::TestAppContext,
    ) {
        use serde_json::Value;
        let runtime = Runtime::new().unwrap();
        let (client, rx) = crate::connection::tests::unconfirmed_runs(&runtime);
        let dir = tempfile::tempdir().unwrap();
        let chat = Uuid::new_v4();
        let (view, cx) = cx.add_window_view(|_, cx| {
            let mut server =
                Servers::with_settings(runtime, Some(dir.path().join("servers.json")), cx);
            server.load = None;
            server.select_chat(chat, cx);
            server.apply(
                Update::Models(vec!["gpt-6.2-sol".into(), "gpt-6-luna".into()]),
                cx,
            );
            server.apply(
                Update::Snapshot {
                    chats: vec![],
                    runs: vec![],
                    approvals: vec![],
                    artifacts: vec![],
                },
                cx,
            );
            server.client = Some(client);
            server
        });
        let send = |server: &mut Servers, cx: &mut Context<Servers>| {
            let key = server
                .submit_prompt(SendKind::Message, "Hello".into(), cx)
                .unwrap();
            let body = rx.recv_timeout(std::time::Duration::from_secs(5)).unwrap();
            assert_eq!(body["run_key"], key.to_string());
            body
        };
        let reload = |server: &mut Servers, cx: &mut Context<Servers>| {
            server.profiles = Profiles::load(&dir.path().join("servers.json")).unwrap();
            server.conversation.drafts.clear();
            server.ensure_draft(cx);
        };
        cx.update(|_, app| {
            view.update(app, |server, cx| {
                let first = send(server, cx);
                assert_eq!(first["model"], "gpt-6-luna");
                assert_eq!(
                    first["time_zone"],
                    wakefold_chat_ui::schedules::local_zone()
                );
                assert!(first.get("replace_paused").is_none());
                assert_eq!(server.selected_model(chat), Some("gpt-6-luna"));
                server.runs = vec![
                    serde_json::from_value(serde_json::json!({
                        "run_key":"another", "run_id":7, "agent_id":1, "task":"Other",
                        "latest_event":"model_call_requested", "status":"paused"
                    }))
                    .unwrap(),
                ];
                // Simulate a lost response followed by a pause on another device.
                reload(server, cx);
                assert_eq!(send(server, cx), first);

                let replacement = Uuid::new_v4();
                server.chat = Some(replacement);
                server.ensure_draft(cx);
                let original = send(server, cx);
                assert_eq!(original["replace_paused"], 7);
                assert!(original.get("time_zone").is_none());
                reload(server, cx);
                server.runs[0].run_id = 8;
                assert_eq!(send(server, cx), original);

                for target in [None, Some(7)] {
                    let legacy_chat = Uuid::new_v4();
                    let key = Uuid::new_v4();
                    let saved = match target {
                        Some(id) => serde_json::json!({"request": key, "replace_paused": id}),
                        None => serde_json::json!(key),
                    };
                    server.chat = Some(legacy_chat);
                    server.ensure_draft(cx);
                    server
                        .profiles
                        .pending_requests
                        .entry(LOCAL.into())
                        .or_default()
                        .insert(legacy_chat, serde_json::from_value(saved).unwrap());
                    let retry = send(server, cx);
                    assert_eq!(retry["run_key"], key.to_string());
                    assert!(retry.get("model").is_none());
                    assert!(retry.get("time_zone").is_none());
                    assert_eq!(
                        retry.get("replace_paused"),
                        target.map(Value::from).as_ref()
                    );
                }
            })
        });
    }
}
