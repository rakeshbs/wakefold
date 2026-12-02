//! Requests for the local companion, authenticated separately from the chat API.
use super::*;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Inventory {
    pub providers: Vec<Provider>,
    pub accounts: Vec<Account>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Provider {
    pub service: String,
    pub display_name: String,
    pub description: Option<String>,
    pub tools: Option<ToolPreview>,
    #[serde(default)]
    pub auth_types: Vec<String>,
    #[serde(default)]
    pub connection_mode: ConnectionMode,
}

#[derive(Deserialize)]
pub(crate) struct ToolPreview {
    pub count: usize,
    pub examples: Vec<String>,
}

impl Provider {
    pub(crate) fn summary(&self) -> Option<String> {
        if let Some(description) = self
            .description
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return Some(description.to_owned());
        }
        let examples = &self.tools.as_ref()?.examples;
        (!examples.is_empty()).then(|| {
            examples
                .iter()
                .map(|name| tool_label(name))
                .collect::<Vec<_>>()
                .join(" · ")
        })
    }
}

pub(crate) fn tool_label(name: &str) -> String {
    let mut label = name.replace('_', " ");
    if let Some(first) = label.get_mut(..1) {
        first.make_ascii_uppercase();
    }
    label
}

#[derive(Clone, Copy, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ConnectionMode {
    Enable,
    Connect,
    AddCredentials,
    #[serde(rename = "setup_oauth")]
    SetupOAuth,
    #[default]
    #[serde(other)]
    Details,
}

impl ConnectionMode {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Enable => "Choose tools",
            Self::Connect => "Connect",
            Self::AddCredentials => "Add credentials",
            Self::SetupOAuth => "Set up sign-in",
            Self::Details => "Details",
        }
    }
}

#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Account {
    pub id: String,
    pub service: String,
    pub alias: String,
    pub auth_type: String,
    pub status: String,
    pub display_name: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Setup {
    pub auth: Vec<Auth>,
    pub oauth_client: Option<OAuthClient>,
    pub homepage_url: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct OAuthClient {
    pub configured: bool,
    pub expected_redirect_uri: String,
    #[serde(default)]
    pub automatic: bool,
    pub local: Option<bool>,
}

impl OAuthClient {
    pub(crate) fn ready(&self) -> bool {
        self.local.unwrap_or(true) && (self.configured || self.automatic)
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Auth {
    #[serde(rename = "type")]
    pub kind: String,
    pub label: Option<String>,
    pub description: Option<String>,
    pub client_setup: Option<ClientGuide>,
    #[serde(default)]
    pub fields: Vec<Field>,
    #[serde(default)]
    pub client_fields: Vec<Field>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ClientGuide {
    pub docs_url: Option<String>,
    #[serde(default)]
    pub steps: Vec<String>,
}

#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Field {
    pub key: String,
    pub label: String,
    #[serde(default)]
    pub required: bool,
    #[serde(default)]
    pub secret: bool,
    #[serde(default)]
    pub input_type: String,
    pub placeholder: Option<String>,
    pub description: Option<String>,
    pub default_value: Option<String>,
    pub location: Option<String>,
}

impl Field {
    pub(crate) fn masked(&self) -> bool {
        self.secret
            || self.input_type == "password"
            || self.location.as_deref() == Some("secretExtra")
            || self.key == "clientSecret"
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Authorization {
    pub authorization_url: String,
    pub connection_request_id: String,
}

#[derive(Deserialize)]
pub(crate) struct RequestStatus {
    pub status: String,
}

#[derive(Deserialize)]
pub(crate) struct AccountActions {
    pub actions: Vec<AccountAction>,
    pub allowed: Option<std::collections::BTreeSet<String>>,
}

#[derive(Deserialize)]
pub(crate) struct GoogleDocPreview {
    pub(crate) title: String,
    pub(crate) html: String,
}

#[derive(Deserialize)]
pub(crate) struct AccountAction {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub description: String,
}

impl Daemon {
    pub(crate) async fn google_doc_preview(
        &self,
        directory: &Path,
        account: &str,
        document: &str,
    ) -> Result<GoogleDocPreview> {
        let encode =
            |part| percent_encoding::utf8_percent_encode(part, percent_encoding::NON_ALPHANUMERIC);
        let path = format!(
            "connections/accounts/{}/google-docs/{}",
            encode(account),
            encode(document)
        );
        self.connections(directory, reqwest::Method::GET, &path, None)
            .await
    }

    pub(crate) async fn connections<T: DeserializeOwned>(
        &self,
        directory: &Path,
        method: reqwest::Method,
        path: &str,
        body: Option<Value>,
    ) -> Result<T> {
        ensure!(
            self.url.as_str() == LOCAL,
            "Connections are available on the local Paperwing profile."
        );
        let token = tokio::fs::read_to_string(directory.join("connections.key"))
            .await
            .context("Start the local daemon with OpenConnector to manage connections.")?;
        let mut request = self
            .http
            .request(method, self.url.join(path)?)
            .bearer_auth(token);
        if path == "connections/requests" {
            request = request.timeout(Duration::from_secs(40));
        }
        if let Some(body) = body {
            request = request.json(&body);
        }
        let response = request
            .send()
            .await
            .context("Could not reach the local daemon.")?;
        if !response.status().is_success() {
            let status = response.status();
            if let Ok(body) = response.json::<Value>().await
                && let Some(error) = body["error"].as_str()
            {
                bail!("{error}");
            }
            bail!("The Connections request failed ({status}).");
        }
        if response.status() == reqwest::StatusCode::NO_CONTENT {
            return Ok(serde_json::from_value(Value::Null)?);
        }
        Ok(response.json().await?)
    }
}

pub(crate) fn segment(value: &str) -> String {
    percent_encoding::utf8_percent_encode(value, percent_encoding::NON_ALPHANUMERIC).to_string()
}
