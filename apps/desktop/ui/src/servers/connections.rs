//! The local OpenConnector catalog and browser sign-in flow.
use super::*;
use crate::connection::connections::{
    Account, AccountAction, AccountActions, Authorization, Field, Inventory, RequestStatus, Setup,
    segment,
};
use reqwest::Method;
use serde_json::{Map, Value, json};
use std::collections::BTreeSet;
use std::future::Future;

const GOOGLE_SERVICES: &[&str] = &["gmail", "googledrive", "googledocs", "googlesheets"];
const GOOGLE_CLIENTS_URL: &str = "https://console.cloud.google.com/apis/credentials";
const PAGE: usize = 50;

pub(super) struct ConnectionsView {
    inventory: Option<Inventory>,
    search: Entity<TextInput>,
    limit: usize,
    google: bool,
    detail: Option<Detail>,
    access: Option<AccessEditor>,
    request: Option<Task<()>>,
    sign_in_url: Option<String>,
    notice: Option<String>,
    error: Option<String>,
}

struct AccessEditor {
    account: String,
    actions: Vec<AccountAction>,
    allowed: BTreeSet<String>,
}

struct Detail {
    service: String,
    name: String,
    setup: Setup,
    selected: usize,
    fields: Vec<FormField>,
    confirm_disconnect: Option<String>,
    edit_client: bool,
}

struct FormField {
    definition: Field,
    input: Option<Entity<TextInput>>,
    secret: Option<String>,
}

impl FormField {
    fn new(definition: &Field, cx: &mut Context<Servers>) -> Self {
        let input = (!definition.secret).then(|| {
            cx.new(|cx| {
                if definition.input_type == "textarea" {
                    TextInput::multiline("Enter value", cx)
                } else {
                    TextInput::with_placeholder("Enter value", cx)
                }
            })
        });
        Self {
            definition: definition.clone(),
            input,
            secret: None,
        }
    }

    fn value(&self, cx: &Context<Servers>) -> Option<String> {
        let value = match &self.input {
            Some(input) => input.read(cx).text(),
            None => self.secret.as_deref()?,
        };
        (!value.trim().is_empty()).then(|| value.to_owned())
    }
}

impl Detail {
    fn select(&mut self, index: usize, cx: &mut Context<Servers>) {
        let Some(auth) = self.setup.auth.get(index) else {
            return;
        };
        self.selected = index;
        let fields = if auth.kind == "oauth2" {
            &auth.client_fields
        } else {
            &auth.fields
        };
        self.fields = fields
            .iter()
            .map(|field| FormField::new(field, cx))
            .collect();
    }
}

enum Reply {
    Inventory(Inventory),
    Setup {
        service: String,
        name: String,
        setup: Setup,
    },
    Authorization(Authorization),
    Status(RequestStatus),
    ClientSaved(String),
    AccountChanged,
    Actions(String, AccountActions),
    ActionsSaved,
}

impl Servers {
    pub(super) fn connection_nav_label(&self) -> &'static str {
        if self.active.url == LOCAL {
            "Connections"
        } else {
            "MCP servers"
        }
    }

    pub(super) fn open_connection_nav(&mut self, cx: &mut Context<Self>) {
        if self.active.url == LOCAL {
            self.show_connections(cx);
        } else {
            self.show_mcp(cx);
        }
    }

    pub(super) fn show_connections(&mut self, cx: &mut Context<Self>) {
        self.home.leave();
        self.form = None;
        self.mcp = None;
        let search = cx.new(|cx| TextInput::with_placeholder("Search services", cx));
        cx.observe(&search, |s, _, cx| {
            if let Some(view) = &mut s.connections {
                view.google = false;
                view.limit = PAGE;
                cx.notify();
            }
        })
        .detach();
        self.connections = Some(ConnectionsView {
            inventory: None,
            search,
            limit: PAGE,
            google: false,
            detail: None,
            access: None,
            request: None,
            sign_in_url: None,
            notice: None,
            error: None,
        });
        self.refresh_connections(cx);
        cx.notify();
    }

    fn connections_request<F>(
        &mut self,
        request: impl FnOnce(Daemon, PathBuf) -> F + Send + 'static,
        cx: &mut Context<Self>,
    ) where
        F: Future<Output = Result<Reply>> + Send + 'static,
    {
        let Some(view) = &mut self.connections else {
            return;
        };
        if view.request.is_some() {
            return;
        }
        let Some((client, directory)) = self.client.clone().zip(local_daemon::config_dir()) else {
            view.error = Some("Connect to the local Paperwing daemon.".into());
            cx.notify();
            return;
        };
        view.error = None;
        let task = self
            .runtime
            .spawn(async move { request(client, directory).await });
        view.request = Some(cx.spawn(async move |entity, cx| {
            let result = task
                .await
                .map_err(anyhow::Error::from)
                .and_then(|result| result);
            let _ = entity.update(cx, |s, cx| s.connections_reply(result, cx));
        }));
        cx.notify();
    }

    fn connections_reply(&mut self, result: Result<Reply>, cx: &mut Context<Self>) {
        let Some(view) = &mut self.connections else {
            return;
        };
        view.request = None;
        match result {
            Ok(Reply::Inventory(inventory)) => view.inventory = Some(inventory),
            Ok(Reply::Setup {
                service,
                name,
                setup,
            }) => {
                let mut detail = Detail {
                    service,
                    name,
                    setup,
                    selected: 0,
                    fields: Vec::new(),
                    confirm_disconnect: None,
                    edit_client: false,
                };
                detail.select(0, cx);
                view.detail = Some(detail);
            }
            Ok(Reply::Authorization(authorization)) => {
                let url = reqwest::Url::parse(&authorization.authorization_url);
                if !url.is_ok_and(|url| url.scheme() == "https" && url.has_host()) {
                    view.error = Some("The provider gave Paperwing an invalid sign-in URL.".into());
                    cx.notify();
                    return;
                }
                cx.open_url(&authorization.authorization_url);
                view.sign_in_url = Some(authorization.authorization_url);
                view.notice = Some("Finish sign-in in your browser, then return here.".into());
                self.poll_connection(authorization.connection_request_id, cx);
            }
            Ok(Reply::Status(status)) => {
                view.sign_in_url = None;
                if status.status == "connected" {
                    view.notice = Some("Account connected.".into());
                    self.refresh_connections(cx);
                } else {
                    view.notice = None;
                    view.error = Some(
                        match status.status.as_str() {
                            "expired" => "Sign-in expired. Start a new sign-in to try again.",
                            "failed" => {
                                "Sign-in was canceled or the provider could not complete it."
                            }
                            _ => "The provider returned an unknown sign-in status.",
                        }
                        .into(),
                    );
                }
            }
            Ok(Reply::ClientSaved(service)) => {
                if let Some(detail) = &mut view.detail {
                    if let Some(client) = &mut detail.setup.oauth_client {
                        client.configured = true;
                    }
                    detail.edit_client = false;
                    detail.select(detail.selected, cx);
                }
                view.notice = Some("OAuth client saved.".into());
                self.begin_sign_in(service, None, cx);
            }
            Ok(Reply::AccountChanged) => {
                view.notice = Some("Connections updated.".into());
                self.refresh_connections(cx);
            }
            Ok(Reply::Actions(account, mut result)) => {
                result.actions.sort_by(|a, b| {
                    (a.id != "gmail.send_email", &a.name)
                        .cmp(&(b.id != "gmail.send_email", &b.name))
                });
                view.access = Some(AccessEditor {
                    account,
                    actions: result.actions,
                    allowed: result.allowed.unwrap_or_default(),
                });
                view.notice = None;
            }
            Ok(Reply::ActionsSaved) => {
                view.access = None;
                view.notice = Some("Agent access updated.".into());
            }
            Err(error) => {
                view.sign_in_url = None;
                view.notice = None;
                view.error = Some(error.to_string());
            }
        }
        cx.notify();
    }

    fn refresh_connections(&mut self, cx: &mut Context<Self>) {
        self.connections_request(
            |client, directory| async move {
                Ok(Reply::Inventory(
                    client
                        .connections(&directory, Method::GET, "connections", None)
                        .await?,
                ))
            },
            cx,
        );
    }

    fn open_connection_provider(&mut self, service: String, name: String, cx: &mut Context<Self>) {
        self.connections_request(
            move |client, directory| async move {
                let path = format!("connections/providers/{}", segment(&service));
                let setup = client
                    .connections(&directory, Method::GET, &path, None)
                    .await?;
                Ok(Reply::Setup {
                    service,
                    name,
                    setup,
                })
            },
            cx,
        );
    }

    fn begin_sign_in(&mut self, service: String, account: Option<String>, cx: &mut Context<Self>) {
        self.connections_request(
            move |client, directory| async move {
                let body = json!({"service": service, "account": account});
                Ok(Reply::Authorization(
                    client
                        .connections(&directory, Method::POST, "connections/requests", Some(body))
                        .await?,
                ))
            },
            cx,
        );
    }

    fn poll_connection(&mut self, id: String, cx: &mut Context<Self>) {
        // Dropping the view stops the UI poll, even if the browser later completes OAuth.
        let Some((client, directory)) = self.client.clone().zip(local_daemon::config_dir()) else {
            return;
        };
        let Some(view) = &mut self.connections else {
            return;
        };
        let runtime = self.runtime.handle().clone();
        view.request = Some(cx.spawn(async move |entity, cx| {
            let path = format!("connections/requests/{}", segment(&id));
            let mut result = Ok(Reply::Status(RequestStatus {
                status: "expired".into(),
            }));
            for _ in 0..305 {
                let client = client.clone();
                let directory = directory.clone();
                let path = path.clone();
                let request = runtime.spawn(async move {
                    tokio::time::sleep(std::time::Duration::from_secs(2)).await;
                    client
                        .connections::<RequestStatus>(&directory, Method::GET, &path, None)
                        .await
                });
                match request.await.map_err(anyhow::Error::from).and_then(|r| r) {
                    Ok(status) if status.status == "initiated" => continue,
                    outcome => {
                        result = outcome.map(Reply::Status);
                        break;
                    }
                }
            }
            let _ = entity.update(cx, |s, cx| s.connections_reply(result, cx));
        }));
    }

    fn save_connection_form(&mut self, cx: &mut Context<Self>) {
        let Some(view) = &mut self.connections else {
            return;
        };
        let Some(detail) = &mut view.detail else {
            return;
        };
        let Some(auth) = detail.setup.auth.get(detail.selected) else {
            return;
        };
        let mut values = Map::new();
        let mut secret_extra = Map::new();
        for field in &detail.fields {
            match field.value(cx) {
                Some(value) => {
                    let key = &field.definition.key;
                    let extra =
                        auth.kind == "oauth2" && key != "clientSecret" && field.definition.secret;
                    if extra {
                        secret_extra.insert(key.clone(), Value::String(value));
                    } else {
                        values.insert(key.clone(), Value::String(value));
                    }
                }
                None if field.definition.required => {
                    view.error = Some(format!("Enter {}.", field.definition.label));
                    cx.notify();
                    return;
                }
                None => {}
            }
        }
        let service = detail.service.clone();
        let kind = auth.kind.clone();
        self.connections_request(move |client, directory| async move {
            let provider = format!("connections/providers/{}", segment(&service));
            if kind == "oauth2" {
                let client_id = values.remove("clientId").unwrap_or_else(|| json!(""));
                let client_secret = values.remove("clientSecret").unwrap_or_else(|| json!(""));
                let body = json!({
                    "clientId": client_id, "clientSecret": client_secret, "extra": values,
                    "secretExtra": secret_extra, "shareGoogle": GOOGLE_SERVICES.contains(&service.as_str())
                });
                client.connections::<()>(&directory, Method::PUT, &format!("{provider}/oauth-client"), Some(body)).await?;
                Ok(Reply::ClientSaved(service))
            } else {
                let body = json!({"kind": kind, "values": values});
                client.connections::<()>(&directory, Method::POST, &format!("{provider}/credentials"), Some(body)).await?;
                Ok(Reply::AccountChanged)
            }
        }, cx);
    }

    fn disconnect_account(&mut self, id: String, cx: &mut Context<Self>) {
        let Some(detail) = self
            .connections
            .as_mut()
            .and_then(|view| view.detail.as_mut())
        else {
            return;
        };
        if detail.confirm_disconnect.as_deref() != Some(&id) {
            detail.confirm_disconnect = Some(id);
            cx.notify();
            return;
        }
        detail.confirm_disconnect = None;
        self.connections_request(
            move |client, directory| async move {
                let path = format!("connections/accounts/{}", segment(&id));
                client
                    .connections::<()>(&directory, Method::DELETE, &path, None)
                    .await?;
                Ok(Reply::AccountChanged)
            },
            cx,
        );
    }

    fn show_account_actions(&mut self, id: String, cx: &mut Context<Self>) {
        self.connections_request(
            move |client, directory| async move {
                let path = format!("connections/accounts/{}/actions", segment(&id));
                let actions = client
                    .connections(&directory, Method::GET, &path, None)
                    .await?;
                Ok(Reply::Actions(id, actions))
            },
            cx,
        );
    }

    fn save_account_actions(&mut self, cx: &mut Context<Self>) {
        let Some(editor) = self
            .connections
            .as_ref()
            .and_then(|view| view.access.as_ref())
        else {
            return;
        };
        let id = editor.account.clone();
        let body = json!({ "allowed": editor.allowed });
        self.connections_request(
            move |client, directory| async move {
                let path = format!("connections/accounts/{}/actions", segment(&id));
                client
                    .connections::<()>(&directory, Method::PUT, &path, Some(body))
                    .await?;
                Ok(Reply::ActionsSaved)
            },
            cx,
        );
    }

    pub(super) fn connections_view(&self, view: &ConnectionsView, cx: &mut Context<Self>) -> Div {
        let colors = crate::theme::palette(cx);
        let mut body = page(colors, "Connections");
        if let Some(notice) = &view.notice {
            body = body.child(label(notice.clone(), text::BODY, colors.muted));
        }
        if let Some(error) = &view.error {
            body = body.child(label(error.clone(), text::BODY, colors.warning));
        }
        if view.request.is_some() {
            body = body.child(
                row()
                    .gap_3()
                    .child(label("Waiting for OpenConnector…", text::UI, colors.muted))
                    .when_some(view.sign_in_url.as_deref(), |bar, url| {
                        let url = url.to_owned();
                        bar.child(
                            connection_button("copy-sign-in-link", "Copy sign-in link", cx)
                                .on_click(cx.listener(move |_, _, _, cx| {
                                    cx.write_to_clipboard(gpui::ClipboardItem::new_string(
                                        url.clone(),
                                    ));
                                })),
                        )
                        .child(
                            connection_button("stop-sign-in-wait", "Stop waiting", cx).on_click(
                                cx.listener(|s, _, _, cx| {
                                    if let Some(view) = &mut s.connections {
                                        view.request = None;
                                        view.sign_in_url = None;
                                        view.notice = None;
                                        cx.notify();
                                    }
                                }),
                            ),
                        )
                    }),
            );
        } else if let Some(access) = &view.access {
            body = body.child(self.connection_access(access, cx));
        } else if let Some(detail) = &view.detail {
            body = body.child(self.connection_detail(view, detail, cx));
        } else {
            body = body.child(self.connection_catalog(view, cx));
        }
        column()
            .flex_1()
            .min_h_0()
            .child(page_scroll("connections-content", body))
    }

    fn connection_access(&self, access: &AccessEditor, cx: &mut Context<Self>) -> Div {
        let colors = crate::theme::palette(cx);
        let mut body = column().gap_2().child(
            row()
                .gap_2()
                .child(heading(colors, "Agent access", 19.).flex_1())
                .child(
                    connection_button("cancel-account-actions", "Cancel", cx).on_click(
                        cx.listener(|s, _, _, cx| {
                            if let Some(view) = &mut s.connections {
                                view.access = None;
                                view.error = None;
                                cx.notify();
                            }
                        }),
                    ),
                )
                .child(
                    action(colors, "save-account-actions", "Save access", true)
                        .on_click(cx.listener(|s, _, _, cx| s.save_account_actions(cx))),
                ),
        );
        for entry in &access.actions {
            let id = entry.id.clone();
            let checked = access.allowed.contains(&id);
            body = body.child(
                row()
                    .gap_2()
                    .justify_between()
                    .py_1()
                    .child(label(entry.name.clone(), text::BODY, colors.text))
                    .child(
                        action(
                            colors,
                            format!("grant-{id}"),
                            if checked { "Allowed" } else { "Allow" },
                            checked,
                        )
                        .on_click(cx.listener(move |s, _, _, cx| {
                            if let Some(editor) =
                                s.connections.as_mut().and_then(|view| view.access.as_mut())
                            {
                                if !editor.allowed.remove(&id) {
                                    editor.allowed.insert(id.clone());
                                }
                                cx.notify();
                            }
                        })),
                    ),
            );
        }
        body
    }

    fn connection_catalog(&self, view: &ConnectionsView, cx: &mut Context<Self>) -> Div {
        let colors = crate::theme::palette(cx);
        let mut content = column().gap_3().child(
            row()
                .gap_2()
                .child(
                    action(colors, "connect-google", "Connect Google", true).on_click(cx.listener(
                        |s, _, _, cx| {
                            if let Some(view) = &mut s.connections {
                                view.google = true;
                                view.error = None;
                                cx.notify();
                            }
                        },
                    )),
                )
                .child(
                    connection_button("connections-refresh", "Refresh", cx)
                        .on_click(cx.listener(|s, _, _, cx| s.refresh_connections(cx))),
                )
                .child(
                    connection_button("connections-mcp", "MCP servers", cx)
                        .on_click(cx.listener(|s, _, _, cx| s.show_mcp(cx))),
                ),
        );
        let Some(inventory) = &view.inventory else {
            return content;
        };
        let mut connected = inventory
            .accounts
            .iter()
            .filter(|account| account.auth_type != "no_auth")
            .peekable();
        if connected.peek().is_some() {
            content = content.child(heading(colors, "Connected accounts", 17.));
            for account in connected {
                let service = account.service.clone();
                let name = inventory
                    .providers
                    .iter()
                    .find(|p| p.service == service)
                    .map(|p| p.display_name.clone())
                    .unwrap_or(service.clone());
                content = content.child(
                    row()
                        .gap_2()
                        .justify_between()
                        .child(label(
                            format!("{name} · {}", account_name(account)),
                            text::BODY,
                            colors.text,
                        ))
                        .child(
                            connection_button(format!("manage-{}", account.id), "Manage", cx)
                                .on_click(cx.listener(move |s, _, _, cx| {
                                    s.open_connection_provider(service.clone(), name.clone(), cx);
                                })),
                        ),
                );
            }
        }
        if view.google {
            content = content.child(
                row()
                    .gap_2()
                    .child(heading(colors, "Google services", 17.).flex_1())
                    .child(
                        connection_button("connections-all", "All services", cx).on_click(
                            cx.listener(|s, _, _, cx| {
                                if let Some(view) = &mut s.connections {
                                    view.google = false;
                                    cx.notify();
                                }
                            }),
                        ),
                    ),
            );
        } else {
            content = content.child(heading(colors, "All services", 17.)).child(
                div()
                    .border_1()
                    .border_color(rgb(colors.border))
                    .rounded_md()
                    .px_2()
                    .child(view.search.clone()),
            );
        }
        let query = view.search.read(cx).text().trim().to_lowercase();
        let mut providers = inventory
            .providers
            .iter()
            .filter(|p| {
                if view.google {
                    GOOGLE_SERVICES.contains(&p.service.as_str())
                } else {
                    p.display_name.to_lowercase().contains(&query) || p.service.contains(&query)
                }
            })
            .peekable();
        if providers.peek().is_none() {
            content = content.child(label("No matching services.", text::BODY, colors.muted));
        }
        for provider in providers.by_ref().take(view.limit) {
            let service = provider.service.clone();
            let name = provider.display_name.clone();
            let button = if provider.auth_types.iter().all(|kind| kind == "no_auth") {
                "Details"
            } else {
                "Connect"
            };
            content = content.child(
                row()
                    .gap_2()
                    .justify_between()
                    .py_1()
                    .child(label(name.clone(), text::BODY, colors.text))
                    .child(
                        connection_button(format!("provider-{service}"), button, cx).on_click(
                            cx.listener(move |s, _, _, cx| {
                                s.open_connection_provider(service.clone(), name.clone(), cx);
                            }),
                        ),
                    ),
            );
        }
        if providers.peek().is_some() {
            content = content.child(
                connection_button("connections-more", "Show more", cx).on_click(cx.listener(
                    |s, _, _, cx| {
                        if let Some(view) = &mut s.connections {
                            view.limit += PAGE;
                            cx.notify();
                        }
                    },
                )),
            );
        }
        content
    }

    fn connection_detail(
        &self,
        view: &ConnectionsView,
        detail: &Detail,
        cx: &mut Context<Self>,
    ) -> Div {
        let colors = crate::theme::palette(cx);
        let mut body =
            column().gap_3().child(
                row()
                    .gap_2()
                    .child(heading(colors, detail.name.clone(), 19.).flex_1())
                    .child(connection_button("connections-back", "Back", cx).on_click(
                        cx.listener(|s, _, _, cx| {
                            if let Some(view) = &mut s.connections {
                                view.detail = None;
                                view.notice = None;
                                view.error = None;
                                cx.notify();
                            }
                        }),
                    )),
            );
        if let Some(inventory) = &view.inventory {
            for account in inventory
                .accounts
                .iter()
                .filter(|a| a.service == detail.service)
            {
                let no_auth = account.auth_type == "no_auth";
                let description = if no_auth {
                    "Available without sign-in".into()
                } else {
                    format!(
                        "{} · {}",
                        account_name(account),
                        if account.status == "active" {
                            "Connected"
                        } else {
                            "Needs attention"
                        }
                    )
                };
                let id = account.id.clone();
                let action_account = id.clone();
                let service = detail.service.clone();
                let reconnect = id.clone();
                let confirm = detail.confirm_disconnect.as_deref() == Some(&id);
                let mut entry = row()
                    .gap_2()
                    .child(label(description, text::BODY, colors.text).flex_1())
                    .child(
                        connection_button(format!("account-actions-{id}"), "Agent access", cx)
                            .on_click(cx.listener(move |s, _, _, cx| {
                                s.show_account_actions(action_account.clone(), cx)
                            })),
                    );
                if account.auth_type == "oauth2" {
                    entry = entry.child(
                        connection_button(format!("reconnect-{id}"), "Reconnect", cx).on_click(
                            cx.listener(move |s, _, _, cx| {
                                s.begin_sign_in(service.clone(), Some(reconnect.clone()), cx);
                            }),
                        ),
                    );
                }
                body = body.child(entry.when(!no_auth, |entry| {
                    entry.child(
                        connection_button(
                            format!("disconnect-{id}"),
                            if confirm {
                                "Confirm disconnect"
                            } else {
                                "Disconnect"
                            },
                            cx,
                        )
                        .on_click(
                            cx.listener(move |s, _, _, cx| s.disconnect_account(id.clone(), cx)),
                        ),
                    )
                }));
            }
        }
        if detail.setup.auth.len() > 1 {
            let mut choices = row().gap_2().flex_wrap();
            for (index, auth) in detail.setup.auth.iter().enumerate() {
                choices = choices.child(
                    action(
                        colors,
                        format!("auth-{index}"),
                        auth.label.clone().unwrap_or_else(|| {
                            match auth.kind.as_str() {
                                "oauth2" => "OAuth",
                                "api_key" => "API key",
                                "custom_credential" => "Credentials",
                                _ => "No sign-in",
                            }
                            .into()
                        }),
                        index == detail.selected,
                    )
                    .on_click(cx.listener(move |s, _, _, cx| {
                        if let Some(details) =
                            s.connections.as_mut().and_then(|v| v.detail.as_mut())
                        {
                            details.select(index, cx);
                            cx.notify();
                        }
                    })),
                );
            }
            body = body.child(choices);
        }
        let Some(auth) = detail.setup.auth.get(detail.selected) else {
            return body;
        };
        if auth.kind == "no_auth" {
            return body;
        }
        let oauth = auth.kind == "oauth2";
        if oauth {
            let google = GOOGLE_SERVICES.contains(&detail.service.as_str());
            let configured = detail
                .setup
                .oauth_client
                .as_ref()
                .is_some_and(|client| client.configured);
            if configured && !detail.edit_client {
                let service = detail.service.clone();
                return body.child(
                    row()
                        .gap_2()
                        .child(
                            action(
                                colors,
                                "connections-sign-in",
                                if google {
                                    "Sign in with Google"
                                } else {
                                    "Open browser to sign in"
                                },
                                true,
                            )
                            .on_click(cx.listener(
                                move |s, _, _, cx| {
                                    s.begin_sign_in(service.clone(), None, cx);
                                },
                            )),
                        )
                        .child(
                            connection_button("edit-local-oauth-client", "Edit OAuth client", cx)
                                .on_click(cx.listener(|s, _, _, cx| {
                                    if let Some(detail) =
                                        s.connections.as_mut().and_then(|view| view.detail.as_mut())
                                    {
                                        detail.edit_client = true;
                                        cx.notify();
                                    }
                                })),
                        ),
                );
            } else {
                body = body.child(heading(colors, "Set up OAuth client", 17.));
                if google {
                    body = body.child(label(
                        "Add a Google Web application OAuth client once to enable browser sign-in.",
                        text::UI,
                        colors.muted,
                    ));
                    body = body.child(
                        row().child(
                            connection_button("open-google-oauth-clients", "Open Google Cloud", cx)
                                .on_click(
                                    cx.listener(|_, _, _, cx| cx.open_url(GOOGLE_CLIENTS_URL)),
                                ),
                        ),
                    );
                }
                if let Some(client) = &detail.setup.oauth_client {
                    let callback = client.expected_redirect_uri.clone();
                    body = body.child(
                        row()
                            .gap_2()
                            .flex_wrap()
                            .child(label(
                                format!("Callback URI  {callback}"),
                                text::UI,
                                colors.muted,
                            ))
                            .child(
                                connection_button("copy-oauth-callback", "Copy callback URI", cx)
                                    .on_click(cx.listener(move |_, _, _, cx| {
                                        cx.write_to_clipboard(gpui::ClipboardItem::new_string(
                                            callback.clone(),
                                        ));
                                    })),
                            ),
                    );
                }
            }
        }
        for (index, field) in detail.fields.iter().enumerate() {
            let id = format!("connection-field-{index}");
            let title = field.definition.label.clone();
            body = body.child(
                column()
                    .gap_1()
                    .child(label(title, text::SMALL, colors.muted))
                    .when_some(field.input.as_ref(), |field_row, input| {
                        field_row.child(
                            div()
                                .border_1()
                                .border_color(rgb(colors.border))
                                .rounded_md()
                                .px_2()
                                .child(input.clone()),
                        )
                    })
                    .when(field.input.is_none(), |field_row| {
                        field_row.child(
                            row().child(
                                connection_button(
                                    id,
                                    if field.secret.is_some() {
                                        "Replace from clipboard"
                                    } else {
                                        "Paste from clipboard"
                                    },
                                    cx,
                                )
                                .on_click(cx.listener(
                                    move |s, _, _, cx| {
                                        let value =
                                            cx.read_from_clipboard().and_then(|item| item.text());
                                        if let Some(view) = &mut s.connections
                                            && let Some(field) = view
                                                .detail
                                                .as_mut()
                                                .and_then(|detail| detail.fields.get_mut(index))
                                        {
                                            field.secret =
                                                value.filter(|value| !value.trim().is_empty());
                                            view.error = field
                                                .secret
                                                .is_none()
                                                .then(|| "The clipboard is empty.".into());
                                            cx.notify();
                                        }
                                    },
                                )),
                            ),
                        )
                    }),
            );
        }
        body.child(
            row().child(
                action(
                    colors,
                    "connection-save-form",
                    if oauth {
                        "Save and open browser"
                    } else {
                        "Connect"
                    },
                    true,
                )
                .on_click(cx.listener(|s, _, _, cx| s.save_connection_form(cx))),
            ),
        )
    }
}

fn connection_button(
    id: impl Into<gpui::SharedString>,
    caption: &'static str,
    cx: &Context<Servers>,
) -> gpui::Stateful<Div> {
    action(crate::theme::palette(cx), id, caption, false)
}

fn account_name(account: &Account) -> &str {
    if account.display_name.is_empty() {
        &account.alias
    } else {
        &account.display_name
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{TestAppContext, size};

    #[gpui::test]
    fn google_setup_exposes_the_correct_browser_action(cx: &mut TestAppContext) {
        let directory = tempfile::tempdir().unwrap();
        let (view, cx) = cx.add_window_view(|_, cx| {
            let mut server = Servers::with_settings(
                Runtime::new().unwrap(),
                Some(directory.path().join("servers.json")),
                cx,
            );
            server.load = None;
            server.status = Status::Connected;
            server.show_connections(cx);
            server.connections_reply(
                Ok(Reply::Setup {
                    service: "gmail".into(),
                    name: "Gmail".into(),
                    setup: serde_json::from_value(json!({
                        "auth": [{"type": "oauth2"}, {"type": "custom_credential"}],
                        "oauthClient": {
                            "configured": false,
                            "expectedRedirectUri": "http://localhost:3000/oauth/callback"
                        }
                    }))
                    .unwrap(),
                }),
                cx,
            );
            server
        });
        cx.simulate_resize(size(px(1180.), px(745.)));
        cx.run_until_parked();
        assert!(cx.debug_bounds("open-google-oauth-clients").is_some());
        assert!(cx.debug_bounds("copy-oauth-callback").is_some());
        assert!(cx.debug_bounds("connections-sign-in").is_none());

        cx.update(|_, app| {
            view.update(app, |server, cx| {
                server.connections_reply(Ok(Reply::ClientSaved("gmail".into())), cx);
            })
        });
        cx.run_until_parked();
        assert!(cx.debug_bounds("open-google-oauth-clients").is_none());
        assert!(cx.debug_bounds("connections-sign-in").is_some());
    }
}
