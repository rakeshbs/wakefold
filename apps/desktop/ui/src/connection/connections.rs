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
    pub auth_types: Vec<String>,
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
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct OAuthClient {
    pub configured: bool,
    pub expected_redirect_uri: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Auth {
    #[serde(rename = "type")]
    pub kind: String,
    pub label: Option<String>,
    #[serde(default)]
    pub fields: Vec<Field>,
    #[serde(default)]
    pub client_fields: Vec<Field>,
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
pub(crate) struct AccountAction {
    pub id: String,
    pub name: String,
}

impl Daemon {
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
