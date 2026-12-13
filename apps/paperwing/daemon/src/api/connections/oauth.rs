//! Public-client presets and provider-operated dynamic registration.
use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::Path;

use super::*;

const PRESETS_FILE: &str = "openconnector-oauth-presets.json";

#[derive(Default)]
pub(super) struct PublicClients(BTreeMap<String, Preset>);

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Manifest {
    version: u8,
    providers: BTreeMap<String, Preset>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Preset {
    client_id: String,
    #[serde(default)]
    extra: BTreeMap<String, String>,
    requested_scopes: Option<Vec<String>>,
}

struct Registration {
    service: &'static str,
    endpoint: &'static str,
    authorize: &'static str,
    refresh: bool,
}

// These provider-controlled endpoints advertise anonymous public-client
// registration and PKCE S256. Never derive a registration URL from a catalog
// description, a remote MCP server, or a user-supplied OAuth endpoint.
const REGISTRATIONS: &[Registration] = &[
    Registration {
        service: "clickup_mcp",
        endpoint: "https://mcp.clickup.com/oauth/register",
        authorize: "https://mcp.clickup.com/oauth/authorize",
        refresh: false,
    },
    Registration {
        service: "closedloop_ai",
        endpoint: "https://mcp.closedloop.sh/register",
        authorize: "https://mcp.closedloop.sh/authorize",
        refresh: true,
    },
    Registration {
        service: "granola",
        endpoint: "https://mcp-auth.granola.ai/oauth2/register",
        authorize: "https://mcp-auth.granola.ai/oauth2/authorize",
        refresh: true,
    },
    Registration {
        service: "linear_mcp",
        endpoint: "https://mcp.linear.app/register",
        authorize: "https://mcp.linear.app/authorize",
        refresh: true,
    },
    Registration {
        service: "longbridge",
        endpoint: "https://openapi.longbridge.com/oauth2/register",
        authorize: "https://openapi.longbridge.com/oauth2/authorize",
        refresh: true,
    },
    Registration {
        service: "notion_mcp",
        endpoint: "https://mcp.notion.com/register",
        authorize: "https://mcp.notion.com/authorize",
        refresh: true,
    },
    Registration {
        service: "openalex_mcp",
        endpoint: "https://mcp.openalex.org/oauth/register",
        authorize: "https://mcp.openalex.org/authorize",
        refresh: true,
    },
    Registration {
        service: "posthog",
        endpoint: "https://oauth.posthog.com/oauth/register/",
        authorize: "https://oauth.posthog.com/oauth/authorize/",
        refresh: true,
    },
    Registration {
        service: "search1api",
        endpoint: "https://clerk.s1.dev/oauth/register",
        authorize: "https://clerk.s1.dev/oauth/authorize",
        refresh: true,
    },
    Registration {
        service: "sunsama_mcp",
        endpoint: "https://api.sunsama.com/oauth/register",
        authorize: "https://api.sunsama.com/oauth/authorize",
        refresh: true,
    },
];

enum Bootstrap<'a> {
    Preset(&'a Preset),
    Register(&'static Registration),
}

pub(super) struct Provisioned {
    callback: Url,
    authorize: Url,
    client_id: String,
}

impl PublicClients {
    pub(super) fn load(directory: &Path) -> Result<Self, DaemonError> {
        let mut clients = Self::default();
        if let Some(bundled) = option_env!("PAPERWING_PUBLIC_OAUTH_PRESETS") {
            clients.add_manifest(bundled)?;
        }
        match fs::read_to_string(directory.join(PRESETS_FILE)) {
            Ok(local) => clients.add_manifest(&local)?,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
        Ok(clients)
    }

    fn add_manifest(&mut self, data: &str) -> Result<(), DaemonError> {
        let manifest: Manifest = serde_json::from_str(data)
            .map_err(|_| "invalid Paperwing public OAuth preset manifest")?;
        if manifest.version != 1 {
            return Err("unsupported Paperwing public OAuth preset version".into());
        }
        for (service, preset) in manifest.providers {
            if segment(&service).is_err() || !valid_client_id(&preset.client_id) {
                return Err(
                    "invalid provider or client ID in the public OAuth preset manifest".into(),
                );
            }
            self.0.insert(service, preset);
        }
        Ok(())
    }

    pub(super) fn available(&self, provider: &Provider) -> bool {
        self.bootstrap(provider).is_some()
    }

    fn bootstrap(&self, provider: &Provider) -> Option<Bootstrap<'_>> {
        let auth = oauth_metadata(&provider.auth)?;
        if auth["tokenEndpointAuthMethod"] != "none" || auth["pkce"]["method"] != "S256" {
            return None;
        }
        let setup = oauth_metadata(&provider.setup)?;
        let fields = setup["clientFields"].as_array()?;
        if let Some(preset) = self.0.get(&provider.service)
            && compatible(fields, Some(preset))
        {
            return Some(Bootstrap::Preset(preset));
        }
        let register = REGISTRATIONS
            .iter()
            .find(|entry| entry.service == provider.service)?;
        (auth["authorizationUrl"] == register.authorize && compatible(fields, None))
            .then_some(Bootstrap::Register(register))
    }
}

pub(super) fn oauth_metadata(entries: &[Value]) -> Option<&Value> {
    entries.iter().find(|entry| entry["type"] == "oauth2")
}

fn compatible(fields: &[Value], preset: Option<&Preset>) -> bool {
    let public = |field: &Value| {
        field["secret"] == false
            && field["inputType"] != "password"
            && field["location"] != "secretExtra"
            && field["key"] != "clientSecret"
    };
    fields
        .iter()
        .any(|field| field["key"] == "clientId" && public(field))
        && fields
            .iter()
            .filter(|field| field["required"] == true)
            .all(|field| {
                public(field)
                    && (field["key"] == "clientId"
                        || field["defaultValue"]
                            .as_str()
                            .is_some_and(|value| !value.is_empty())
                        || field["key"].as_str().is_some_and(|key| {
                            preset
                                .and_then(|preset| preset.extra.get(key))
                                .is_some_and(|value| !value.is_empty())
                        }))
            })
        && preset.is_none_or(|preset| {
            preset.extra.keys().all(|key| {
                key != "clientId"
                    && fields
                        .iter()
                        .any(|field| field["key"] == key.as_str() && public(field))
            })
        })
}

fn valid_client_id(value: &str) -> bool {
    !value.is_empty() && value.len() <= 1024 && value.bytes().all(|byte| byte.is_ascii_graphic())
}

pub(super) fn local_source(config: &Value) -> bool {
    let source = &config["oauthSource"];
    source.is_null() || source == "local" || source["mode"] == "local"
}

fn loopback_callback(value: &str, origin: &str) -> Result<Url, ApiError> {
    let callback = Url::parse(value).map_err(|_| invalid_callback())?;
    let port = Url::parse(origin)
        .ok()
        .and_then(|url| url.port_or_known_default());
    if callback.scheme() != "http"
        || !matches!(
            callback.host_str(),
            Some("localhost" | "127.0.0.1" | "[::1]")
        )
        || callback.port_or_known_default() != port
        || callback.path() != "/oauth/callback"
        || !callback.username().is_empty()
        || callback.password().is_some()
        || callback.query().is_some()
        || callback.fragment().is_some()
    {
        return Err(invalid_callback());
    }
    Ok(callback)
}

fn invalid_callback() -> ApiError {
    ApiError(
        StatusCode::CONFLICT,
        "OpenConnector did not provide a valid local OAuth callback.",
    )
}

#[derive(Deserialize)]
struct RegistrationReply {
    client_id: String,
    token_endpoint_auth_method: Option<String>,
    redirect_uris: Option<Vec<String>>,
}

impl Manager {
    pub(super) async fn provider(&self, service: &str) -> Result<Provider, ApiError> {
        self.request(
            Method::GET,
            &format!("/api/providers/{}", segment(service)?),
            None,
        )
        .await
    }

    pub(super) async fn provider_setup(&self, service: &str) -> Result<Value, ApiError> {
        self.request(
            Method::GET,
            &format!("/v1/providers/{}/setup", segment(service)?),
            None,
        )
        .await
    }

    pub(super) async fn provision_public_client(
        &self,
        service: &str,
    ) -> Result<Option<Provisioned>, ApiError> {
        let details = self.provider_setup(service).await?;
        let client = &details["oauthClient"];
        if client["configured"] == true {
            return Ok(None);
        }
        let provider = self.provider(service).await?.with_setup(&details);
        let Some(bootstrap) = self.public_clients.bootstrap(&provider) else {
            // Preserve OpenConnector’s regular setup-required response for manual providers.
            return Ok(None);
        };
        let callback = loopback_callback(
            client["expectedRedirectUri"].as_str().unwrap_or_default(),
            &self.origin,
        )?;
        let auth = oauth_metadata(&provider.auth).ok_or_else(unavailable)?;
        let authorize = Url::parse(auth["authorizationUrl"].as_str().unwrap_or_default())
            .ok()
            .filter(|url| {
                url.scheme() == "https"
                    && url.has_host()
                    && url.username().is_empty()
                    && url.password().is_none()
            })
            .ok_or_else(registration_failed)?;
        let mut values = json!({});
        match bootstrap {
            Bootstrap::Preset(preset) => {
                values["clientId"] = json!(preset.client_id);
                if !preset.extra.is_empty() {
                    values["extra"] = json!(preset.extra);
                }
                if let Some(scopes) = &preset.requested_scopes {
                    values["requestedScopes"] = json!(scopes);
                }
            }
            Bootstrap::Register(entry) => {
                let requested_scopes = registration_scopes(entry, auth);
                values["clientId"] = json!(
                    register_client(&self.registration_http, entry, &callback, &requested_scopes)
                        .await?
                );
                if entry.service == "longbridge" {
                    values["requestedScopes"] = json!(requested_scopes);
                }
                // The console can save an explicit registration while Paperwing
                // is waiting for the provider. Prefer it if it arrived first.
                if self.provider_setup(service).await?["oauthClient"]["configured"] == true {
                    return Ok(None);
                }
            }
        }
        let client_id = values["clientId"]
            .as_str()
            .ok_or_else(registration_failed)?
            .to_owned();
        let _: Value = self
            .request(
                Method::PUT,
                &format!("/api/oauth/configs/{}", segment(service)?),
                Some(values),
            )
            .await?;
        Ok(Some(Provisioned {
            callback,
            authorize,
            client_id,
        }))
    }
}

async fn register_client(
    client: &Client,
    entry: &Registration,
    callback: &Url,
    scopes: &[&str],
) -> Result<String, ApiError> {
    let grant_types = if entry.refresh {
        &["authorization_code", "refresh_token"][..]
    } else {
        &["authorization_code"][..]
    };
    let mut body = json!({
        "client_name": "Paperwing",
        "redirect_uris": [callback.as_str()],
        "grant_types": grant_types,
        "response_types": ["code"],
        "token_endpoint_auth_method": "none"
    });
    if !scopes.is_empty() {
        body["scope"] = json!(scopes.join(" "));
    }
    let response = client
        .post(entry.endpoint)
        .json(&body)
        .send()
        .await
        .map_err(|_| registration_failed())?;
    if !response.status().is_success() {
        return Err(registration_failed());
    }
    let result: RegistrationReply = response.json().await.map_err(|_| registration_failed())?;
    if !valid_client_id(&result.client_id)
        || result
            .token_endpoint_auth_method
            .as_deref()
            .is_some_and(|method| method != "none")
        || result
            .redirect_uris
            .is_some_and(|urls| !urls.iter().any(|url| url == callback.as_str()))
    {
        return Err(registration_failed());
    }
    Ok(result.client_id)
}

fn registration_scopes<'a>(entry: &Registration, auth: &'a Value) -> Vec<&'a str> {
    // Longbridge’s public registration uses numeric scope IDs on this host.
    // Request account.read (6) and trade.read (10); trade.write (11) stays out.
    if entry.service == "longbridge" {
        return vec!["6", "10"];
    }
    auth["scopes"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect()
}

fn registration_failed() -> ApiError {
    ApiError(
        StatusCode::BAD_GATEWAY,
        "The provider could not complete automatic setup. Try again or use Advanced setup.",
    )
}

pub(super) fn verify_authorization(
    authorization: &Url,
    provisioned: &Provisioned,
) -> Result<(), ApiError> {
    let challenge = query_value(authorization, "code_challenge").is_some_and(|value| {
        value.len() == 43
            && value
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
    });
    if query_value(authorization, "redirect_uri").as_deref() == Some(provisioned.callback.as_str())
        && query_value(authorization, "client_id").as_deref()
            == Some(provisioned.client_id.as_str())
        && query_value(authorization, "code_challenge_method").as_deref() == Some("S256")
        && query_value(authorization, "state").is_some_and(|state| !state.is_empty())
        && challenge
        && authorization.origin() == provisioned.authorize.origin()
        && authorization.path() == provisioned.authorize.path()
    {
        Ok(())
    } else {
        Err(ApiError(
            StatusCode::BAD_GATEWAY,
            "OpenConnector did not start a compatible public OAuth session.",
        ))
    }
}

fn query_value<'a>(url: &'a Url, key: &str) -> Option<std::borrow::Cow<'a, str>> {
    let mut values = url.query_pairs().filter(|(name, _)| name == key);
    let (_, value) = values.next()?;
    values.next().is_none().then_some(value)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn public_profile_requires_pkce_and_rejects_confidential_fields() {
        let mut clients = PublicClients::default();
        clients
            .add_manifest(r#"{"version":1,"providers":{"example":{"clientId":"public-app"}}}"#)
            .unwrap();
        assert!(clients.add_manifest(r#"{"version":1,"providers":{"example":{"clientId":"app","clientSecret":"secret"}}}"#).is_err());
        let mut provider: Provider = serde_json::from_value(json!({
            "service":"example","displayName":"Example","authTypes":["oauth2"],
            "auth":[{"type":"oauth2","tokenEndpointAuthMethod":"none","pkce":{"method":"S256"}}],
            "setup":[{"type":"oauth2","clientFields":[{"key":"clientId","required":true,"secret":false}]}]
        })).unwrap();
        assert!(clients.available(&provider));
        provider.setup[0]["clientFields"]
            .as_array_mut()
            .unwrap()
            .push(json!({"key":"clientSecret","required":true,"secret":true}));
        assert!(!clients.available(&provider));
        provider.service = "notion_mcp".into();
        provider.auth[0]["authorizationUrl"] = json!("https://example.com/authorize");
        provider.setup[0]["clientFields"]
            .as_array_mut()
            .unwrap()
            .pop();
        assert!(!clients.available(&provider));
        provider.auth[0]["authorizationUrl"] = json!("https://mcp.notion.com/authorize");
        assert!(clients.available(&provider));
    }

    #[test]
    fn authorization_requires_the_local_callback_and_s256() {
        let callback = loopback_callback(
            "http://localhost:3000/oauth/callback",
            "http://127.0.0.1:3000",
        )
        .unwrap();
        assert!(
            loopback_callback(
                "http://localhost:4000/oauth/callback",
                "http://127.0.0.1:3000"
            )
            .is_err()
        );
        assert!(
            loopback_callback(
                "https://elsewhere.example/oauth/callback",
                "http://127.0.0.1:3000"
            )
            .is_err()
        );
        let mut url = Url::parse("https://example.com/authorize").unwrap();
        url.query_pairs_mut()
            .append_pair("redirect_uri", callback.as_str());
        let provisioned = Provisioned {
            callback: callback.clone(),
            authorize: url.clone(),
            client_id: "public-app".into(),
        };
        assert!(verify_authorization(&url, &provisioned).is_err());
        url.query_pairs_mut()
            .append_pair("client_id", "public-app")
            .append_pair("state", "oauth-state")
            .append_pair("code_challenge_method", "S256")
            .append_pair("code_challenge", &"a".repeat(43));
        assert!(verify_authorization(&url, &provisioned).is_ok());
        url.query_pairs_mut()
            .append_pair("redirect_uri", "https://example.com/redirect");
        assert!(verify_authorization(&url, &provisioned).is_err());
    }
}
