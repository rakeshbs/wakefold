use super::*;
use gpui::component::{
    Disableable, Sizable,
    button::{Button, ButtonVariants},
    menu::{DropdownMenu, PopupMenuItem},
};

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
        self.profiles
            .chat_models
            .get(&self.active.url)?
            .get(&chat)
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
        let selected = self.selected_model(chat).map(str::to_owned);
        if self.chat_models.is_empty() && selected.is_none() {
            return None;
        }
        let caption = selected
            .as_deref()
            .map_or_else(|| "Model · Chat default".into(), model_label);
        let trigger = Button::new("chat-model")
            .debug_selector(|| "chat-model".into())
            .ghost()
            .small()
            .compact()
            .label(caption)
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
                    for choice in std::iter::once(None).chain(choices.iter().map(Some)) {
                        let label =
                            choice.map_or_else(|| "Chat default".into(), |id| model_label(id));
                        let choice = choice.cloned();
                        let view = view.clone();
                        let server = server.clone();
                        menu = menu.item(
                            PopupMenuItem::new(label)
                                .checked(choice == selected)
                                .on_click(move |_, window, app| {
                                    let _ = view.update(app, |s, cx| {
                                        if s.active.url == server && s.chat == Some(chat) {
                                            s.choose_model(chat, choice.as_deref(), cx);
                                            if let Some(draft) = s.current_draft() {
                                                window.focus(&draft.input.focus_handle(cx), cx);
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
        let picker = cx.debug_bounds("chat-model").unwrap();
        cx.simulate_click(picker.center(), Default::default());
        cx.run_until_parked();
        cx.simulate_keystrokes("down down enter");
        cx.run_until_parked();
        assert_eq!(
            Profiles::load(&path).unwrap().chat_models[LOCAL][&chat],
            "gpt-6.2-sol"
        );
        cx.update(|_, app| {
            view.update(app, |server, cx| {
                let other = Uuid::new_v4();
                server.select_chat(other, cx);
                assert_eq!(server.selected_model(other), None);
                server.choose_model(other, Some("gpt-6-luna"), cx);
                server.select_chat(chat, cx);
                assert_eq!(server.selected_model(chat), Some("gpt-6.2-sol"));
                server.choose_model(chat, None, cx);
            })
        });
        let saved = Profiles::load(&path).unwrap();
        assert!(!saved.chat_models[LOCAL].contains_key(&chat));
        assert_eq!(saved.chat_models[LOCAL].len(), 1);
    }
}
