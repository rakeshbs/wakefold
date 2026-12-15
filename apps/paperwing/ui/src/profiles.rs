//! Non-secret connection metadata. Tokens live in the platform credential store.
use anyhow::{Context, Result, ensure};
use reqwest::Url;
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs,
    io::ErrorKind,
    path::{Path, PathBuf},
};
use uuid::Uuid;

pub const LOCAL: &str = "http://127.0.0.1:8700/";
#[derive(Clone, Deserialize, Serialize)]
pub struct Profile {
    pub name: String,
    pub url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) ca_file: Option<PathBuf>,
}
impl Profile {
    pub fn local() -> Self {
        Self {
            name: if cfg!(target_os = "macos") {
                "This Mac"
            } else {
                "This computer"
            }
            .into(),
            url: LOCAL.into(),
            ca_file: None,
        }
    }
    pub fn remote(name: &str, address: &str) -> Result<Self> {
        Self::remote_with_ca(name, address, None)
    }

    pub(crate) fn remote_with_ca(
        name: &str,
        address: &str,
        ca_file: Option<PathBuf>,
    ) -> Result<Self> {
        let name = name.trim();
        ensure!(!name.is_empty(), "Enter a server name.");
        let url = Url::parse(address.trim()).context("Enter an HTTPS server address.")?;
        ensure!(
            url.scheme() == "https"
                && url.host().is_some()
                && url.username().is_empty()
                && url.password().is_none()
                && url.path() == "/"
                && url.query().is_none()
                && url.fragment().is_none(),
            "Use an HTTPS address with a host and optional port."
        );
        ensure!(
            ca_file.as_deref().is_none_or(Path::is_absolute),
            "Enter an absolute path to the CA certificate."
        );
        Ok(Self {
            name: name.into(),
            url: url.to_string(),
            ca_file,
        })
    }
    pub fn credential_key(&self) -> String {
        format!("wakefold-desktop:{}", self.url)
    }
}

#[derive(Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct ChatLocation {
    pub chat_id: Uuid,
    pub inspected_child: Option<i64>,
}

/// User choices in one OpenUI card. Reply content and free-text fields have
/// their own lifetimes and are never written with these settings.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct ReplyChoices {
    pub(crate) variables: BTreeMap<String, serde_json::Value>,
    pub(crate) tabs: BTreeMap<String, String>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub(crate) selects: BTreeMap<String, String>,
    pub(crate) sliders: BTreeMap<String, Vec<f64>>,
}

impl ReplyChoices {
    #[cfg(target_os = "macos")]
    pub(crate) fn is_empty(&self) -> bool {
        self.variables.is_empty()
            && self.tabs.is_empty()
            && self.selects.is_empty()
            && self.sliders.is_empty()
    }
}

type ChatReplyChoices = BTreeMap<Uuid, BTreeMap<String, ReplyChoices>>;

#[derive(Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum SendKind {
    #[default]
    Message,
    Attachments,
    Review,
}

/// Older clients saved a UUID or a replacement target without a send kind.
#[derive(Clone, Serialize, Deserialize)]
#[serde(untagged)]
pub(crate) enum PendingSend {
    NewTurn(Uuid),
    WithOptions {
        request: Uuid,
        #[serde(default)]
        kind: SendKind,
        #[serde(skip_serializing_if = "Option::is_none")]
        replace_paused: Option<i64>,
        #[serde(skip_serializing_if = "Option::is_none")]
        time_zone: Option<String>,
    },
}

#[derive(Clone, Default, Serialize, Deserialize)]
pub struct Profiles {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sidebar_width: Option<u16>,
    #[serde(default)]
    pub projects_collapsed: bool,
    #[serde(default, skip_serializing_if = "std::collections::BTreeSet::is_empty")]
    pub project_pins: std::collections::BTreeSet<(String, Uuid, String)>,
    #[serde(default, skip_serializing_if = "std::collections::BTreeSet::is_empty")]
    pub notification_servers: std::collections::BTreeSet<String>,
    pub servers: Vec<Profile>,
    pub selected: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub locations: BTreeMap<String, ChatLocation>,
    /// Model chosen or used for a send, scoped to a server and conversation.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub chat_models: BTreeMap<String, BTreeMap<Uuid, String>>,
    // Only retry identities go to disk. Prompts and answers belong to the daemon.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub pending_requests: BTreeMap<String, BTreeMap<Uuid, PendingSend>>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    reply_choices: BTreeMap<String, ChatReplyChoices>,
}
impl Profiles {
    #[cfg(target_os = "macos")]
    pub(crate) fn reply_choices(
        &self,
        server: &str,
        chat: Uuid,
        run: i64,
        card: &str,
    ) -> ReplyChoices {
        self.reply_choices
            .get(server)
            .and_then(|chats| chats.get(&chat))
            .and_then(|cards| cards.get(&format!("{run}:{card}")))
            .cloned()
            .unwrap_or_default()
    }

    #[cfg(target_os = "macos")]
    pub(crate) fn set_reply_choices(
        &mut self,
        server: &str,
        chat: Uuid,
        run: i64,
        card: &str,
        choices: ReplyChoices,
    ) {
        let key = format!("{run}:{card}");
        if !choices.is_empty() {
            self.reply_choices
                .entry(server.to_owned())
                .or_default()
                .entry(chat)
                .or_default()
                .insert(key, choices);
        } else if let Some(cards) = self
            .reply_choices
            .get_mut(server)
            .and_then(|chats| chats.get_mut(&chat))
        {
            cards.remove(&key);
            if cards.is_empty() {
                self.remove_chat_reply_choices(server, chat);
            }
        }
    }

    pub(crate) fn remove_pending_request(&mut self, server: &str, chat: Uuid) -> bool {
        let Some(requests) = self.pending_requests.get_mut(server) else {
            return false;
        };
        let removed = requests.remove(&chat).is_some();
        if requests.is_empty() {
            self.pending_requests.remove(server);
        }
        removed
    }

    pub(crate) fn remove_chat_reply_choices(&mut self, server: &str, chat: Uuid) -> bool {
        let Some(chats) = self.reply_choices.get_mut(server) else {
            return false;
        };
        let removed = chats.remove(&chat).is_some();
        if chats.is_empty() {
            self.reply_choices.remove(server);
        }
        removed
    }

    pub fn load(path: &Path) -> Result<Self> {
        let bytes = match fs::read(path) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Self::default()),
            Err(e) => return Err(e.into()),
        };
        let mut saved: Self =
            serde_json::from_slice(&bytes).context("Could not read saved server settings.")?;
        for p in &mut saved.servers {
            *p = Profile::remote_with_ca(&p.name, &p.url, p.ca_file.take())?;
        }
        Ok(saved)
    }
    pub fn save(&self, path: &Path) -> Result<()> {
        let directory = path.parent().context("Invalid settings path")?;
        fs::create_dir_all(directory)?;
        let mut file = tempfile::NamedTempFile::new_in(directory)?;
        serde_json::to_writer_pretty(file.as_file_mut(), self)?;
        file.as_file().sync_all()?;
        file.persist(path)?;
        Ok(())
    }
    pub fn remember(&mut self, profile: Profile) {
        self.selected = Some(profile.url.clone());
        if profile.url == LOCAL {
            return;
        }
        if let Some(entry) = self.servers.iter_mut().find(|s| s.url == profile.url) {
            *entry = profile;
        } else {
            self.servers.push(profile);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn server_certificate_survives_profile_reload() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("servers.json");
        let mut profiles = Profiles::default();
        let mut server = Profile::remote("Home", "https://home.example")?;
        let ca = directory.path().join("private.pem");
        server.ca_file = Some(ca.clone());
        profiles.remember(server);
        profiles.save(&path)?;
        assert_eq!(Profiles::load(&path)?.servers[0].ca_file, Some(ca));

        profiles.servers[0].ca_file = Some("relative.pem".into());
        profiles.save(&path)?;
        assert!(Profiles::load(&path).is_err());
        Ok(())
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn reply_choices_survive_reload_and_reset_only_the_intended_card() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let location = directory.path().join("settings.json");
        let chat = Uuid::new_v4();
        let other = Uuid::new_v4();
        let mut profiles = Profiles::default();
        let choices = ReplyChoices {
            variables: BTreeMap::from([("$scenario".into(), serde_json::json!("high"))]),
            selects: BTreeMap::from([("forecast".into(), "high".into())]),
            tabs: BTreeMap::from([("savings".into(), "forecast".into())]),
            sliders: BTreeMap::from([("years".into(), vec![10.])]),
        };
        profiles.set_reply_choices(LOCAL, chat, 3, "savings", choices.clone());
        profiles.set_reply_choices(LOCAL, other, 3, "savings", choices.clone());
        profiles.save(&location)?;
        let mut profiles = Profiles::load(&location)?;
        assert_eq!(profiles.reply_choices(LOCAL, chat, 3, "savings"), choices);
        assert!(profiles.reply_choices(LOCAL, chat, 4, "savings").is_empty());
        assert!(
            profiles
                .reply_choices("https://example.test/", chat, 3, "savings")
                .is_empty()
        );
        profiles.set_reply_choices(LOCAL, chat, 3, "savings", ReplyChoices::default());
        profiles.save(&location)?;
        let profiles = Profiles::load(&location)?;
        assert!(profiles.reply_choices(LOCAL, chat, 3, "savings").is_empty());
        assert_eq!(profiles.reply_choices(LOCAL, other, 3, "savings"), choices);
        Ok(())
    }
}
