//! The local OpenConnector catalog and browser sign-in flow.
mod catalog;
use super::*;
use crate::connection::connections::{
    Account, AccountAction, AccountActions, Authorization, ConnectionMode, Field, Inventory,
    OAuthClient, RequestStatus, Setup, segment, tool_label,
};
use gpui::{AnimationExt, SpringAnimation};
use reqwest::Method;
use serde_json::{Map, Value, json};
use std::collections::BTreeSet;
use std::future::Future;
use std::time::{Duration, Instant};

const GOOGLE_SERVICES: &[&str] = &["gmail", "googledrive", "googledocs", "googlesheets"];
const PAGE: usize = 50;

pub(super) struct ConnectionsView {
    inventory: Option<Inventory>,
    search: Entity<TextInput>,
    catalog_scroll: ScrollHandle,
    limit: usize,
    inventory_request: Option<Task<()>>,
    detail: Option<Detail>,
    access: Option<AccessEditor>,
    request: Option<(Pending, Task<()>)>,
    notice: Option<String>,
    error: Option<String>,
}

enum Pending {
    OpeningPage,
    Submitting,
    BrowserSignIn(String),
}

struct AccessEditor {
    account: String,
    actions: Vec<AccountAction>,
    allowed: BTreeSet<String>,
    search: Entity<TextInput>,
    feedback: Option<(SelectionChange, Instant)>,
}

enum SelectionChange {
    Tool(String),
    Bulk,
}

struct Detail {
    service: String,
    name: String,
    setup: Setup,
    selected: usize,
    fields: Vec<FormField>,
    confirm_disconnect: Option<String>,
    registration: RegistrationView,
    show_setup_guide: bool,
    credential_account: Option<String>,
    adding_account: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RegistrationView {
    Closed,
    Open,
    AddressCopied,
}

struct FormField {
    definition: Field,
    input: Entity<TextInput>,
}

impl FormField {
    fn new(definition: &Field, cx: &mut Context<Servers>) -> Self {
        let input = cx.new(|cx| {
            TextInput::credential(
                definition.placeholder.clone().unwrap_or_default(),
                definition.default_value.clone().unwrap_or_default(),
                matches!(definition.input_type.as_str(), "textarea" | "json"),
                definition.masked(),
                cx,
            )
        });
        Self {
            definition: definition.clone(),
            input,
        }
    }

    fn value(&self, cx: &Context<Servers>) -> Option<String> {
        let value = self.input.read(cx).text();
        (!value.trim().is_empty()).then(|| value.to_owned())
    }
}

impl Detail {
    fn preferred_auth(&self) -> usize {
        let oauth_first = self
            .setup
            .oauth_client
            .as_ref()
            .is_some_and(OAuthClient::ready)
            || GOOGLE_SERVICES.contains(&self.service.as_str());
        if !self.adding_account
            && let Some(index) = self
                .setup
                .auth
                .iter()
                .position(|auth| auth.kind == "no_auth")
        {
            return index;
        }
        let methods = if oauth_first {
            ["oauth2", "api_key", "custom_credential", "no_auth"]
        } else {
            ["api_key", "custom_credential", "oauth2", "no_auth"]
        };
        methods
            .iter()
            .find_map(|kind| self.setup.auth.iter().position(|auth| auth.kind == *kind))
            .unwrap_or(0)
    }

    fn select(&mut self, index: usize, cx: &mut Context<Servers>) {
        let Some(auth) = self.setup.auth.get(index) else {
            return;
        };
        self.selected = index;
        self.registration = RegistrationView::Closed;
        self.show_setup_guide = false;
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
    pub(super) fn opening_connection_page(&self) -> bool {
        self.connections
            .as_ref()
            .is_some_and(|v| matches!(&v.request, Some((Pending::OpeningPage, _))))
    }

    pub(super) fn browsing_connections(&self) -> bool {
        self.connections.as_ref().is_some_and(|view| {
            view.detail.is_none()
                && view.access.is_none()
                && matches!(view.request, None | Some((Pending::OpeningPage, _)))
        })
    }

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
        self.history = None;
        self.home.leave();
        self.form = None;
        self.mcp = None;
        let search = cx.new(|cx| TextInput::with_placeholder("Search services or accounts", cx));
        let mut previous_query = String::new();
        cx.observe(&search, move |s, input, cx| {
            let query = input.read(cx).text();
            if let Some(view) = &mut s.connections
                && query != previous_query
            {
                previous_query = query.to_owned();
                view.limit = PAGE;
                view.catalog_scroll.set_offset(Default::default());
                cx.notify();
            }
        })
        .detach();
        self.connections = Some(ConnectionsView {
            inventory: None,
            search,
            catalog_scroll: ScrollHandle::new(),
            limit: PAGE,
            inventory_request: None,
            detail: None,
            access: None,
            request: None,
            notice: None,
            error: None,
        });
        self.refresh_connections(cx);
        cx.notify();
    }

    fn connections_request<F>(
        &mut self,
        pending: Pending,
        request: impl FnOnce(Daemon, PathBuf) -> F + Send + 'static,
        cx: &mut Context<Self>,
    ) where
        F: Future<Output = Result<Reply>> + Send + 'static,
    {
        let Some(view) = &mut self.connections else {
            return;
        };
        if matches!(
            &view.request,
            Some((Pending::Submitting | Pending::BrowserSignIn(_), _))
        ) {
            return;
        }
        let Some((client, directory)) = self.client.clone().zip(local_daemon::config_dir()) else {
            view.error = Some("Connect to the local Paperwing daemon.".into());
            cx.notify();
            return;
        };
        view.error = None;
        view.notice = None;
        let task = self
            .runtime
            .spawn(async move { request(client, directory).await });
        view.request = Some((
            pending,
            cx.spawn(async move |entity, cx| {
                let result = task
                    .await
                    .map_err(anyhow::Error::from)
                    .and_then(|result| result);
                let _ = entity.update(cx, |s, cx| s.connections_reply(result, cx));
            }),
        ));
        cx.notify();
    }

    fn connections_reply(&mut self, result: Result<Reply>, cx: &mut Context<Self>) {
        let Some(view) = &mut self.connections else {
            return;
        };
        view.request = None;
        match result {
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
                    registration: RegistrationView::Closed,
                    show_setup_guide: false,
                    credential_account: None,
                    adding_account: false,
                };
                detail.select(detail.preferred_auth(), cx);
                view.detail = Some(detail);
                view.notice = None;
            }
            Ok(Reply::Authorization(authorization)) => {
                let url = reqwest::Url::parse(&authorization.authorization_url);
                if !url.is_ok_and(|url| url.scheme() == "https" && url.has_host()) {
                    view.error = Some("The provider gave Paperwing an invalid sign-in URL.".into());
                    cx.notify();
                    return;
                }
                cx.open_url(&authorization.authorization_url);
                view.notice = None;
                self.poll_connection(authorization, cx);
            }
            Ok(Reply::Status(status)) => {
                if status.status == "connected" {
                    if let Some(detail) = &mut view.detail {
                        detail.adding_account = false;
                    }
                    view.notice = Some("Connected".into());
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
                    detail.select(detail.selected, cx);
                }
                self.begin_sign_in(service, None, cx);
                if let Some(view) = &mut self.connections {
                    view.notice = Some("Sign-in setup saved for this device.".into());
                }
            }
            Ok(Reply::AccountChanged) => {
                if let Some(detail) = &mut view.detail {
                    detail.credential_account = None;
                    detail.adding_account = false;
                    detail.select(detail.selected, cx);
                }
                view.notice = Some("Connections updated.".into());
                self.refresh_connections(cx);
            }
            Ok(Reply::Actions(account, mut result)) => {
                for action in &mut result.actions {
                    action.name = tool_label(&action.name);
                }
                result.actions.sort_by(|a, b| a.name.cmp(&b.name));
                let search = cx.new(|cx| TextInput::with_placeholder("Search tools", cx));
                cx.observe(&search, |_, _, cx| cx.notify()).detach();
                view.access = Some(AccessEditor {
                    account,
                    actions: result.actions,
                    allowed: result.allowed.unwrap_or_default(),
                    search,
                    feedback: None,
                });
                view.notice = None;
            }
            Ok(Reply::ActionsSaved) => {
                view.access = None;
                view.notice = Some("Agent access updated.".into());
            }
            Err(error) => {
                view.notice = None;
                view.error = Some(error.to_string());
            }
        }
        cx.notify();
    }

    fn refresh_connections(&mut self, cx: &mut Context<Self>) {
        let Some(view) = &mut self.connections else {
            return;
        };
        let Some((client, directory)) = self.client.clone().zip(local_daemon::config_dir()) else {
            view.error = Some("Connect to the local Paperwing daemon.".into());
            cx.notify();
            return;
        };
        view.error = None;
        // Keep the current page interactive while its inventory refreshes.
        let fetch = self.runtime.spawn(async move {
            client
                .connections(&directory, Method::GET, "connections", None)
                .await
        });
        view.inventory_request = Some(cx.spawn(async move |entity, cx| {
            let result = fetch.await.map_err(anyhow::Error::from).and_then(|r| r);
            let _ = entity.update(cx, |s, cx| s.inventory_reply(result, cx));
        }));
        cx.notify();
    }

    fn inventory_reply(&mut self, result: Result<Inventory>, cx: &mut Context<Self>) {
        let Some(view) = &mut self.connections else {
            return;
        };
        view.inventory_request = None;
        match result {
            Ok(inventory) => view.inventory = Some(inventory),
            Err(error) => {
                view.error.get_or_insert_with(|| error.to_string());
            }
        }
        cx.notify();
    }

    fn open_connection_provider(&mut self, service: String, name: String, cx: &mut Context<Self>) {
        self.connections_request(
            Pending::OpeningPage,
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
            Pending::Submitting,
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

    fn poll_connection(&mut self, authorization: Authorization, cx: &mut Context<Self>) {
        // Dropping the view stops the UI poll, even if the browser later completes OAuth.
        let Some(view) = &mut self.connections else {
            return;
        };
        let Some((client, directory)) = self.client.clone().zip(local_daemon::config_dir()) else {
            view.error = Some("Reconnect to the local Paperwing daemon to check sign-in.".into());
            cx.notify();
            return;
        };
        let runtime = self.runtime.handle().clone();
        view.request = Some((
            Pending::BrowserSignIn(authorization.authorization_url),
            cx.spawn(async move |entity, cx| {
                let path = format!(
                    "connections/requests/{}",
                    segment(&authorization.connection_request_id)
                );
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
            }),
        ));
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
                    if field.definition.input_type == "json"
                        && serde_json::from_str::<Value>(&value).is_err()
                    {
                        view.error =
                            Some(format!("Enter valid JSON for {}.", field.definition.label));
                        cx.notify();
                        return;
                    }
                    let extra = auth.kind == "oauth2"
                        && key != "clientSecret"
                        && (field.definition.location.as_deref() == Some("secretExtra")
                            || field.definition.masked());
                    if extra {
                        secret_extra.insert(key.clone(), Value::String(value));
                    } else {
                        values.insert(key.clone(), Value::String(value));
                    }
                }
                None if field.definition.required
                    && !(auth.kind == "oauth2"
                        && field.definition.key == "clientSecret"
                        && detail
                            .setup
                            .oauth_client
                            .as_ref()
                            .is_some_and(|client| client.configured)) =>
                {
                    view.error = Some(format!("Enter {}.", field.definition.label));
                    cx.notify();
                    return;
                }
                None => {}
            }
        }
        let service = detail.service.clone();
        let account = detail.credential_account.clone();
        let kind = auth.kind.clone();
        self.connections_request(Pending::Submitting, move |client, directory| async move {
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
                let body = json!({"kind": kind, "values": values, "account": account});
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
            Pending::Submitting,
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

    fn edit_account_credentials(&mut self, account: String, kind: &str, cx: &mut Context<Self>) {
        let Some(view) = &mut self.connections else {
            return;
        };
        let Some(detail) = &mut view.detail else {
            return;
        };
        let Some(index) = detail.setup.auth.iter().position(|auth| auth.kind == kind) else {
            return;
        };
        detail.credential_account = Some(account);
        detail.select(index, cx);
        view.error = None;
        view.notice = None;
        cx.notify();
    }

    fn show_account_actions(&mut self, id: String, cx: &mut Context<Self>) {
        self.connections_request(
            Pending::OpeningPage,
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
            Pending::Submitting,
            move |client, directory| async move {
                let path = format!("connections/accounts/{}/actions", segment(&id));
                client
                    .connections::<()>(&directory, Method::PUT, &path, Some(body))
                    .await
                    .map_err(|error| anyhow::anyhow!("{error} Reopen Agent access to check the saved selection, or retry Save access."))?;
                Ok(Reply::ActionsSaved)
            },
            cx,
        );
    }

    pub(super) fn connections_view(
        &self,
        view: &ConnectionsView,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let colors = crate::theme::palette(cx);
        let mut body = column().flex_1().min_h_0().min_w_0();
        if let Some(error) = &view.error {
            body = body.child(
                label(error.clone(), text::UI, colors.warning)
                    .mx_6()
                    .mt_3()
                    .p_2()
                    .rounded_md()
                    .bg(rgb(colors.warning_surface)),
            );
        }
        if let Some(notice) = &view.notice {
            body = body.child(
                row()
                    .gap_2()
                    .mx_6()
                    .mt_3()
                    .p_2()
                    .rounded_md()
                    .bg(rgb(colors.tint))
                    .child(Icon::Check.draw(15., colors.accent))
                    .child(label(notice.clone(), text::UI, colors.accent)),
            );
        }
        let pending = view.request.as_ref().map(|(pending, _)| pending);
        let page = if let Some(Pending::BrowserSignIn(url)) = pending {
            self.browser_sign_in_wait(url, cx)
        } else if let Some(Pending::Submitting) = pending {
            column()
                .m_6()
                .child(label("Working…", text::UI, colors.muted))
        } else if let Some(access) = &view.access {
            self.connection_access(view, access, window, cx)
        } else if let Some(detail) = &view.detail {
            column().flex_1().min_h_0().child(page_scroll(
                "connection-detail",
                self.connection_detail(view, detail, cx)
                    .w_full()
                    .max_w(px(PAGE_WIDTH))
                    .p_6(),
            ))
        } else {
            self.connection_catalog(view, cx)
        };
        // One stable spring holds the previous depth, including across loading frames.
        let depth = f32::from(u8::from(view.detail.is_some()) + u8::from(view.access.is_some()));
        body.overflow_hidden().child(
            page.relative()
                .debug_selector(|| "connections-page".into())
                .with_spring(
                    "connections-navigation",
                    SpringAnimation::new(crate::motion::SLIDE).to(depth),
                    move |page, position| page.left(px(8. * (depth - position).clamp(-1., 1.))),
                ),
        )
    }

    fn browser_sign_in_wait(&self, url: &str, cx: &mut Context<Self>) -> Div {
        let colors = crate::theme::palette(cx);
        let open = url.to_owned();
        let copy = url.to_owned();
        column()
            .m_6()
            .gap_3()
            .child(
                row()
                    .gap_2()
                    .debug_selector(|| "waiting-for-browser".into())
                    .child(crate::motion::run_spinner(colors.accent))
                    .child(heading(colors, "Waiting for browser sign-in", text::BODY)),
            )
            .child(
                row()
                    .flex_wrap()
                    .gap_2()
                    .child(
                        action(colors, "reopen-sign-in", "Open browser", true)
                            .on_click(cx.listener(move |_, _, _, cx| cx.open_url(&open))),
                    )
                    .child(
                        connection_button("copy-sign-in-link", "Copy sign-in link", cx).on_click(
                            cx.listener(move |_, _, _, cx| {
                                cx.write_to_clipboard(gpui::ClipboardItem::new_string(copy.clone()))
                            }),
                        ),
                    )
                    .child(
                        connection_button("stop-sign-in-wait", "Stop waiting", cx).on_click(
                            cx.listener(|s, _, _, cx| {
                                if let Some(view) = &mut s.connections {
                                    view.request = None;
                                    view.notice = None;
                                    cx.notify();
                                }
                            }),
                        ),
                    ),
            )
    }

    fn connection_access(
        &self,
        view: &ConnectionsView,
        access: &AccessEditor,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let colors = crate::theme::palette(cx);
        let (mut toggled_tool, mut bulk_highlight) = (None, 0.);
        if let Some((change, started)) = &access.feedback
            && !cx.reduce_motion()
        {
            let duration = match change {
                SelectionChange::Tool(_) => Duration::from_millis(140),
                SelectionChange::Bulk => Duration::from_millis(260),
            };
            let elapsed = cx.background_executor().now() - *started;
            if elapsed < duration {
                let progress =
                    gpui::ease_out_quint()(elapsed.as_secs_f32() / duration.as_secs_f32());
                match change {
                    SelectionChange::Tool(id) => toggled_tool = Some((id, progress)),
                    SelectionChange::Bulk => bulk_highlight = 1. - progress,
                }
                window.request_animation_frame();
            }
        }
        let mut header = column()
            .gap_2()
            .px_6()
            .pt_5()
            .pb_3()
            .w_full()
            .max_w(px(PAGE_WIDTH));
        let inventory = view.inventory.as_ref();
        let account = inventory.and_then(|i| i.accounts.iter().find(|a| a.id == access.account));
        let provider =
            account.and_then(|a| inventory?.providers.iter().find(|p| p.service == a.service));
        let service = provider
            .map(|p| p.display_name.as_str())
            .or_else(|| view.detail.as_ref().map(|d| d.name.as_str()))
            .or_else(|| account.map(|a| a.service.as_str()));
        let context = match (service, account) {
            (Some(name), Some(a)) if a.auth_type != "no_auth" => {
                format!("{name} · {}", account_name(a))
            }
            (Some(name), _) => name.to_owned(),
            _ => "this connection".into(),
        };
        header = header
            .child(heading(colors, "Agent access", text::DISPLAY))
            .child(label(
                format!("Choose which tools your agent can use with {context}."),
                text::UI,
                colors.muted,
            ))
            .child(search_field(
                &access.search,
                "clear-connection-search",
                colors,
                cx,
            ))
            .child(
                row()
                    .flex_wrap()
                    .gap_2()
                    .child(
                        connection_button("select-all-actions", "Select all", cx).on_click(
                            cx.listener(|s, _, _, cx| {
                                if let Some(editor) =
                                    s.connections.as_mut().and_then(|v| v.access.as_mut())
                                {
                                    editor.allowed =
                                        editor.actions.iter().map(|a| a.id.clone()).collect();
                                    editor.feedback = Some((
                                        SelectionChange::Bulk,
                                        cx.background_executor().now(),
                                    ));
                                    cx.notify();
                                }
                            }),
                        ),
                    )
                    .child(
                        connection_button("deselect-all-actions", "Deselect all", cx).on_click(
                            cx.listener(|s, _, _, cx| {
                                if let Some(editor) =
                                    s.connections.as_mut().and_then(|v| v.access.as_mut())
                                {
                                    editor.allowed.clear();
                                    editor.feedback = Some((
                                        SelectionChange::Bulk,
                                        cx.background_executor().now(),
                                    ));
                                    cx.notify();
                                }
                            }),
                        ),
                    ),
            );
        let footer = row()
            .w_full()
            .max_w(px(PAGE_WIDTH))
            .flex_none()
            .flex_wrap()
            .gap_2()
            .px_6()
            .py_3()
            .border_t_1()
            .border_color(rgb(colors.border))
            .child(
                label(
                    format!(
                        "{} of {} selected",
                        access.allowed.len(),
                        access.actions.len()
                    ),
                    text::UI,
                    colors.text,
                )
                .rounded_md()
                .px_2()
                .py_1()
                .bg(gpui::rgba(
                    (colors.accent << 8) | (72. * bulk_highlight) as u32,
                )),
            )
            .child(div().flex_1())
            .child(
                connection_button("cancel-account-actions", "Cancel", cx).on_click(cx.listener(
                    |s, _, _, cx| {
                        if let Some(view) = &mut s.connections {
                            view.access = None;
                            view.error = None;
                            cx.notify();
                        }
                    },
                )),
            )
            .child(
                action(colors, "save-account-actions", "Save access", true)
                    .on_click(cx.listener(|s, _, _, cx| s.save_account_actions(cx))),
            );
        let query = access.search.read(cx).text().trim().to_lowercase();
        let mut rows = column().px_6().pb_6().w_full().max_w(px(PAGE_WIDTH));
        let mut visible = access
            .actions
            .iter()
            .filter(|a| {
                a.name.to_lowercase().contains(&query)
                    || a.id.to_lowercase().contains(&query)
                    || a.description.to_lowercase().contains(&query)
            })
            .peekable();
        if visible.peek().is_none() {
            rows = rows.child(label(
                if query.is_empty() {
                    "This service has no tools to share."
                } else {
                    "No tools match your search."
                },
                text::UI,
                colors.muted,
            ));
        }
        for entry in visible {
            let id = entry.id.clone();
            let checked = access.allowed.contains(&id);
            let fill = match toggled_tool {
                Some((tool, progress)) if tool == &id => {
                    if checked {
                        progress
                    } else {
                        1. - progress
                    }
                }
                _ => f32::from(u8::from(checked)),
            };
            let checkbox = row()
                .flex_none()
                .size(px(18.))
                .rounded_sm()
                .border_1()
                .justify_center()
                .border_color(rgb(if checked {
                    colors.accent
                } else {
                    colors.secondary
                }))
                .when(fill > 0., |b| {
                    b.child(
                        row()
                            .size_full()
                            .rounded_sm()
                            .justify_center()
                            .bg(rgb(colors.accent))
                            .opacity(fill)
                            .child(Icon::Check.draw(13., colors.on_accent)),
                    )
                });
            rows = rows.child(
                hit(format!("grant-{id}"))
                    .w_full()
                    .gap_3()
                    .px_3()
                    .py_2()
                    .when(checked, |row| {
                        row.bg(gpui::rgba((colors.accent << 8) | 0x0b))
                    })
                    .border_b_1()
                    .border_color(rgb(colors.border))
                    .hover(move |b| b.bg(rgb(colors.tint)))
                    .child(checkbox)
                    .child(
                        column()
                            .flex_1()
                            .min_w_0()
                            .gap_1()
                            .child(heading(colors, entry.name.clone(), text::UI))
                            .when(
                                !entry.description.trim().is_empty()
                                    && entry.description != entry.name,
                                |text| {
                                    text.child(label(
                                        entry.description.clone(),
                                        text::SMALL,
                                        colors.muted,
                                    ))
                                },
                            ),
                    )
                    .on_click(cx.listener(move |s, _, _, cx| {
                        if let Some(editor) = s.connections.as_mut().and_then(|v| v.access.as_mut())
                        {
                            if !editor.allowed.remove(&id) {
                                editor.allowed.insert(id.clone());
                            }
                            editor.feedback = Some((
                                SelectionChange::Tool(id.clone()),
                                cx.background_executor().now(),
                            ));
                            cx.notify();
                        }
                    })),
            );
        }
        column()
            .flex_1()
            .min_h_0()
            .child(header)
            .child(page_scroll("connection-actions", rows))
            .child(footer)
    }

    fn connection_detail(
        &self,
        view: &ConnectionsView,
        detail: &Detail,
        cx: &mut Context<Self>,
    ) -> Div {
        let colors = crate::theme::palette(cx);
        let mut body = column()
            .gap_3()
            .child(
                row().child(
                    hit("connections-back")
                        .gap_1()
                        .py_1()
                        .child(Icon::Right.draw_turned(12., colors.secondary, 2.))
                        .child(label("Connections", text::UI, colors.muted))
                        .on_click(cx.listener(|s, _, _, cx| {
                            if let Some(view) = &mut s.connections {
                                view.detail = None;
                                view.request = None;
                                view.notice = None;
                                view.error = None;
                                s.refresh_connections(cx);
                                cx.notify();
                            }
                        })),
                ),
            )
            .child(
                row()
                    .gap_3()
                    .child(catalog::service_mark(
                        &detail.service,
                        &detail.name,
                        46.,
                        colors,
                    ))
                    .child(
                        column()
                            .flex_1()
                            .min_w_0()
                            .gap_1()
                            .child(heading(colors, detail.name.clone(), text::DISPLAY))
                            .when_some(
                                view.inventory
                                    .as_ref()
                                    .and_then(|i| {
                                        i.providers.iter().find(|p| p.service == detail.service)
                                    })
                                    .and_then(|p| p.summary()),
                                |col, description| {
                                    col.child(label(description, text::UI, colors.muted))
                                },
                            ),
                    ),
            );
        let mut has_account = false;
        if let Some(inventory) = &view.inventory {
            for account in inventory
                .accounts
                .iter()
                .filter(|a| a.service == detail.service)
            {
                let no_auth = account.auth_type == "no_auth";
                has_account |= !no_auth;
                let title = if no_auth {
                    "Public access"
                } else {
                    account_name(account)
                };
                let (status, ink) = if no_auth {
                    ("No sign-in needed", colors.icon_blue)
                } else if account.status == "active" {
                    ("Connected", colors.accent)
                } else {
                    ("Needs attention", colors.warning)
                };
                let id = account.id.clone();
                let action_account = id.clone();
                let service = detail.service.clone();
                let reconnect = id.clone();
                let confirm = detail.confirm_disconnect.as_deref() == Some(&id);
                let mut entry = row().flex_wrap().gap_2().child(
                    action(
                        colors,
                        format!("account-actions-{id}"),
                        "Agent access",
                        true,
                    )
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
                } else if matches!(account.auth_type.as_str(), "api_key" | "custom_credential") {
                    let kind = account.auth_type.clone();
                    let edit = id.clone();
                    entry = entry.child(
                        connection_button(format!("replace-{id}"), "Edit credentials", cx)
                            .on_click(cx.listener(move |s, _, _, cx| {
                                s.edit_account_credentials(edit.clone(), &kind, cx)
                            })),
                    );
                }
                let card = connection_panel(colors).child(
                    row()
                        .gap_2()
                        .flex_wrap()
                        .child(sidebar_icon(
                            if no_auth { Icon::Plug } else { Icon::Person },
                            ink,
                        ))
                        .child(heading(colors, title.to_owned(), text::BODY))
                        .child(catalog::status_label(status.to_owned(), ink)),
                );
                body = body.child(card.child(entry.when(!no_auth, |entry| {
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
                })));
            }
        }
        if has_account && detail.credential_account.is_none() {
            body = body.child(
                row().child(
                    connection_button(
                        "toggle-add-account",
                        if detail.adding_account {
                            "Cancel adding account"
                        } else {
                            "Add another account"
                        },
                        cx,
                    )
                    .on_click(cx.listener(|s, _, _, cx| {
                        if let Some(view) = &mut s.connections
                            && let Some(detail) = &mut view.detail
                        {
                            detail.adding_account = !detail.adding_account;
                            detail.select(detail.preferred_auth(), cx);
                            view.error = None;
                            cx.notify();
                        }
                    })),
                ),
            );
            if !detail.adding_account {
                return body;
            }
        }
        if detail.setup.auth.len() > 1 && detail.credential_account.is_none() {
            body = body.child(heading(colors, "How to connect", text::BODY));
            let mut choices = row().gap_2().flex_wrap();
            for (index, auth) in detail.setup.auth.iter().enumerate() {
                choices = choices.child(
                    action(
                        colors,
                        format!("auth-{index}"),
                        match auth.kind.as_str() {
                            "oauth2" => "Browser sign-in".to_owned(),
                            "api_key" => "API key".to_owned(),
                            "no_auth" => "No sign-in".to_owned(),
                            _ => auth
                                .label
                                .clone()
                                .unwrap_or_else(|| "Account details".into()),
                        },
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
            let client = detail.setup.oauth_client.as_ref();
            if client.is_some_and(|client| client.local == Some(false)) {
                return body.child(label(
                    "Set this provider’s OAuth source to Local in OpenConnector.",
                    text::BODY,
                    colors.warning,
                ));
            }
            let ready = client.is_some_and(OAuthClient::ready);
            let closed = detail.registration == RegistrationView::Closed;
            let mut sign_in = connection_panel(colors);
            if closed {
                let (title, explanation) = if ready {
                    (
                        "Sign in to your account",
                        format!(
                            "Your browser will open so you can sign in to {} and review access.",
                            detail.name
                        ),
                    )
                } else {
                    (
                        "Set up browser sign-in",
                        format!(
                            "Register Paperwing with {} once on this device. Then you can sign in with your own account.",
                            if GOOGLE_SERVICES.contains(&detail.service.as_str()) {
                                "Google"
                            } else {
                                &detail.name
                            }
                        ),
                    )
                };
                sign_in = sign_in
                    .child(heading(colors, title, text::BODY))
                    .child(label(explanation, text::UI, colors.muted));
            }
            let service = detail.service.clone();
            let caption = match (ready, closed) {
                (_, false) => "Close setup",
                (true, true) => "Advanced setup",
                (false, true) => "Set up on this device",
            };
            let controls = row()
                .gap_2()
                .flex_wrap()
                .when(ready && closed, |row| {
                    row.child(
                        action(colors, "connections-sign-in", "Connect", true).on_click(
                            cx.listener(move |s, _, _, cx| {
                                s.begin_sign_in(service.clone(), None, cx)
                            }),
                        ),
                    )
                })
                .child(
                    action(colors, "edit-local-oauth-client", caption, !ready && closed).on_click(
                        cx.listener(|s, _, _, cx| {
                            if let Some(view) = &mut s.connections
                                && let Some(detail) = &mut view.detail
                            {
                                if detail.registration == RegistrationView::Closed {
                                    detail.registration = RegistrationView::Open;
                                } else {
                                    detail.select(detail.selected, cx);
                                    view.error = None;
                                }
                                cx.notify();
                            }
                        }),
                    ),
                );
            body = if closed {
                body.child(sign_in.child(controls))
            } else {
                body.child(controls)
            };
            if closed {
                return body;
            }
        }
        let guide_url = auth
            .client_setup
            .as_ref()
            .and_then(|guide| guide.docs_url.as_deref())
            .or_else(|| {
                (oauth && GOOGLE_SERVICES.contains(&detail.service.as_str()))
                    .then_some("https://oomol.com/docs/openconnector-google-oauth-app/")
            })
            .or(detail.setup.homepage_url.as_deref())
            .and_then(safe_link);
        let steps = auth
            .client_setup
            .as_ref()
            .map(|guide| guide.steps.as_slice())
            .unwrap_or_default();
        if oauth {
            body = body.child(self.oauth_registration(detail, guide_url.as_deref(), cx));
        }
        if (!oauth && guide_url.is_some()) || !steps.is_empty() || auth.description.is_some() {
            body = body.child(
                row().child(
                    connection_button(
                        "toggle-setup-guide",
                        if detail.show_setup_guide {
                            "Hide instructions"
                        } else if oauth {
                            "More provider instructions"
                        } else {
                            "Setup instructions"
                        },
                        cx,
                    )
                    .on_click(cx.listener(|s, _, _, cx| {
                        if let Some(detail) = s.connections.as_mut().and_then(|v| v.detail.as_mut())
                        {
                            detail.show_setup_guide = !detail.show_setup_guide;
                            cx.notify();
                        }
                    })),
                ),
            );
        }
        if detail.show_setup_guide {
            if let Some(description) = &auth.description {
                body = body.child(label(description.clone(), text::UI, colors.muted));
            }
            if !oauth && let Some(url) = guide_url {
                body = body.child(
                    row().child(
                        connection_button("connection-provider-help", "Provider instructions", cx)
                            .on_click(cx.listener(move |_, _, _, cx| cx.open_url(&url))),
                    ),
                );
            }
            for step in steps {
                body = body.child(label(step.clone(), text::UI, colors.muted));
            }
        }
        body.child(self.connection_credential_form(detail, oauth, cx))
    }

    fn oauth_registration(
        &self,
        detail: &Detail,
        guide_url: Option<&str>,
        cx: &mut Context<Self>,
    ) -> Div {
        let colors = crate::theme::palette(cx);
        let google = GOOGLE_SERVICES.contains(&detail.service.as_str());
        let mut guide = connection_panel(colors).child(heading(
            colors,
            if google {
                "Register Paperwing with Google"
            } else {
                "Register Paperwing with the service"
            },
            17.,
        ));
        if google {
            guide = guide.child(label(
                "In Google Cloud, open your project and create a Web application client. For a new project, the setup guide covers enabling the API and configuring consent.",
                text::UI, colors.text,
            ));
        } else {
            guide = guide.child(label(
                format!("Open the developer settings for {} and create or edit the app you’ll use with Paperwing.", detail.name),
                text::UI, colors.text,
            ));
        }
        let mut links = row().gap_2().flex_wrap();
        if google {
            links = links.child(
                connection_button("open-google-clients", "Open Google Cloud", cx).on_click(
                    |_, _, cx| cx.open_url("https://console.cloud.google.com/auth/clients"),
                ),
            );
        }
        if let Some(url) = guide_url {
            let url = url.to_owned();
            let caption = if detail.setup.homepage_url.as_ref() == Some(&url) {
                "Open provider website"
            } else {
                "Open setup guide"
            };
            links = links.child(
                connection_button("connection-provider-help", caption, cx)
                    .on_click(move |_, _, cx| cx.open_url(&url)),
            );
        }
        if google || guide_url.is_some() {
            guide = guide.child(links);
        }
        if let Some(client) = &detail.setup.oauth_client
            && !client.expected_redirect_uri.is_empty()
        {
            let address = client.expected_redirect_uri.clone();
            let destination = if google {
                "In Google Cloud, paste this URL under Authorized redirect URIs and save. Google sends you back to Paperwing here after sign-in."
            } else {
                "Paste this URL into the service’s Callback URL or Redirect URI field. It tells the service where to send you after sign-in."
            };
            let caption = if detail.registration == RegistrationView::AddressCopied {
                "URL copied"
            } else {
                "Copy URL"
            };
            guide = guide.child(
                column()
                    .gap_2()
                    .p_3()
                    .rounded_md()
                    .bg(rgb(colors.tint))
                    .child(heading(colors, "Callback URL (redirect URI)", text::BODY))
                    .child(label(destination, text::UI, colors.text))
                    .child(
                        row()
                            .gap_2()
                            .flex_wrap()
                            .child(label(address.clone(), text::UI, colors.muted))
                            .child(
                                connection_button("copy-oauth-callback", caption, cx).on_click(
                                    cx.listener(move |s, _, _, cx| {
                                        cx.write_to_clipboard(gpui::ClipboardItem::new_string(
                                            address.clone(),
                                        ));
                                        if let Some(detail) =
                                            s.connections.as_mut().and_then(|v| v.detail.as_mut())
                                        {
                                            detail.registration = RegistrationView::AddressCopied;
                                            cx.notify();
                                        }
                                    }),
                                ),
                            ),
                    ),
            );
        }
        guide
    }

    fn connection_credential_form(
        &self,
        detail: &Detail,
        oauth: bool,
        cx: &mut Context<Self>,
    ) -> Div {
        let colors = crate::theme::palette(cx);
        let replacing = detail.credential_account.is_some();
        let existing_oauth_client = detail
            .setup
            .oauth_client
            .as_ref()
            .is_some_and(|client| client.configured);
        let mut body = connection_panel(colors);
        if oauth {
            let instruction = if GOOGLE_SERVICES.contains(&detail.service.as_str()) {
                "Paste the client ID and client secret from Google. Paperwing uses them for Gmail, Drive, Docs, and Sheets on this device."
            } else {
                "Paste the app details from the service, then continue to browser sign-in."
            };
            body = body
                .child(heading(colors, "Finish in Paperwing", 17.))
                .child(label(instruction, text::UI, colors.muted));
        } else {
            let title = if replacing {
                "Update account details"
            } else {
                "Enter your account details"
            };
            body = body.child(heading(colors, title, text::BODY)).child(label(
                format!(
                    "Paperwing saves these details on this device to connect to {}.",
                    detail.name
                ),
                text::UI,
                colors.muted,
            ));
        }
        for (index, field) in detail.fields.iter().enumerate() {
            let definition = &field.definition;
            let keep_secret = oauth && existing_oauth_client && definition.key == "clientSecret";
            let caption = if definition.required && !keep_secret {
                definition.label.clone()
            } else {
                format!("{} (optional)", definition.label)
            };
            let id = format!("connection-field-{index}");
            let mut item = column()
                .gap_1()
                .child(heading(colors, caption, text::UI))
                .child(
                    div()
                        .id(gpui::SharedString::from(id.clone()))
                        .debug_selector(move || id.clone())
                        .border_1()
                        .border_color(rgb(colors.border))
                        .rounded_md()
                        .bg(rgb(colors.surface))
                        .px_2()
                        .when(
                            matches!(definition.input_type.as_str(), "textarea" | "json")
                                && !definition.masked(),
                            |field| field.min_h(px(76.)),
                        )
                        .child(field.input.clone()),
                );
            if keep_secret {
                item = item.child(label(
                    "Leave blank to keep the saved secret when the client ID is unchanged.",
                    text::UI,
                    colors.muted,
                ));
            } else if let Some(description) = &definition.description {
                item = item.child(label(description.clone(), text::UI, colors.muted));
                if let Some(url) = description
                    .split_whitespace()
                    .find_map(|part| safe_link(part.trim_matches(|c: char| "()[]<>.,".contains(c))))
                {
                    item = item.child(
                        row().child(
                            connection_button(
                                format!("help-field-{index}"),
                                "Open provider page",
                                cx,
                            )
                            .on_click(cx.listener(move |_, _, _, cx| cx.open_url(&url))),
                        ),
                    );
                }
            }
            body = body.child(item);
        }
        let title = if oauth {
            "Save and open browser"
        } else if replacing {
            "Save replacement"
        } else {
            "Save and connect"
        };
        body.child(
            row()
                .gap_2()
                .child(
                    action(colors, "connection-save-form", title, true)
                        .on_click(cx.listener(|s, _, _, cx| s.save_connection_form(cx))),
                )
                .when(replacing, |row| {
                    row.child(
                        connection_button("cancel-credential-replacement", "Cancel", cx).on_click(
                            cx.listener(|s, _, _, cx| {
                                if let Some(detail) =
                                    s.connections.as_mut().and_then(|view| view.detail.as_mut())
                                {
                                    detail.credential_account = None;
                                    detail.select(detail.selected, cx);
                                    cx.notify();
                                }
                            }),
                        ),
                    )
                }),
        )
    }
}

fn connection_panel(colors: crate::theme::Palette) -> Div {
    column()
        .w_full()
        .min_w_0()
        .gap_3()
        .p_4()
        .rounded_lg()
        .border_1()
        .border_color(rgb(colors.border))
        .bg(rgb(colors.surface))
}

fn safe_link(value: &str) -> Option<String> {
    let url = reqwest::Url::parse(value).ok()?;
    (url.scheme() == "https"
        && url.has_host()
        && url.username().is_empty()
        && url.password().is_none())
    .then(|| url.into())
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
    fn back_restores_the_filtered_catalog_and_reverses_the_slide(cx: &mut TestAppContext) {
        let directory = tempfile::tempdir().unwrap();
        let (view, cx) = cx.add_window_view(|_, cx| {
            let mut s = Servers::with_settings(
                Runtime::new().unwrap(),
                Some(directory.path().join("servers.json")),
                cx,
            );
            s.load = None;
            s.show_connections(cx);
            let providers: Vec<_> = (0..70)
                .map(|i| {
                    json!({
                        "service": format!("mail-{i}"), "displayName": format!("Mail {i}")
                    })
                })
                .collect();
            s.inventory_reply(
                Ok(serde_json::from_value(json!({"accounts":[], "providers":providers})).unwrap()),
                cx,
            );
            s
        });
        cx.simulate_resize(size(px(960.), px(650.)));
        cx.run_until_parked();
        let search = cx.debug_bounds("connections-search").unwrap().center();
        cx.simulate_click(search, Default::default());
        cx.simulate_input("Mail");
        cx.run_until_parked();
        let scroll = cx.update(|_, app| {
            view.update(app, |s, cx| {
                let catalog = s.connections.as_mut().unwrap();
                catalog.limit += PAGE;
                cx.notify();
                catalog.catalog_scroll.clone()
            })
        });
        cx.run_until_parked();
        let position = cx
            .debug_bounds("connections-service-list")
            .unwrap()
            .center();
        cx.simulate_event(gpui::ScrollEvent {
            position,
            delta: gpui::ScrollDelta::Pixels(gpui::point(px(0.), px(-320.))),
            ..Default::default()
        });
        cx.run_until_parked();
        let offset = scroll.offset();
        assert!(offset.y < px(0.));
        let left = cx.debug_bounds("connections-page").unwrap().left();
        cx.update(|_, app| {
            app.set_reduce_motion(false);
            view.update(app, |s, cx| {
                s.connections_reply(
                    Ok(Reply::Setup {
                        service: "mail-42".into(),
                        name: "Mail 42".into(),
                        setup: serde_json::from_value(json!({"auth":[]})).unwrap(),
                    }),
                    cx,
                )
            });
        });
        cx.run_until_parked();
        assert!(cx.debug_bounds("connections-page").unwrap().left() > left);
        cx.executor().advance_clock(Duration::from_secs(1));
        cx.update(|window, app| window.draw(app).clear(app));
        assert_eq!(cx.debug_bounds("connections-page").unwrap().left(), left);
        let back = cx.debug_bounds("connections-back").unwrap().center();
        cx.simulate_click(back, Default::default());
        cx.run_until_parked();
        assert!(cx.debug_bounds("connections-page").unwrap().left() < left);
        cx.update(|window, app| {
            app.set_reduce_motion(true);
            window.draw(app).clear(app);
            let catalog = view.read(app).connections.as_ref().unwrap();
            assert_eq!(catalog.search.read(app).text(), "Mail");
            assert_eq!(catalog.limit, 2 * PAGE);
        });
        assert_eq!(cx.debug_bounds("connections-page").unwrap().left(), left);
        assert_eq!(scroll.offset(), offset);
    }

    #[gpui::test]
    fn sign_in_waits_for_confirmation_and_clears_on_cancel_or_failure(cx: &mut TestAppContext) {
        let directory = tempfile::tempdir().unwrap();
        let (view, cx) = cx.add_window_view(|_, cx| {
            // The test supplies every sign-in reply on GPUI's deterministic thread.
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            let mut s =
                Servers::with_settings(runtime, Some(directory.path().join("servers.json")), cx);
            s.load = None;
            s.show_connections(cx);
            // The connections client rejects remote profiles before reading a key or sending a request.
            let profile = Profile::remote("Test", "https://example.invalid").unwrap();
            s.client = Some(Daemon::new(&profile, Some("fixture"), None).unwrap());
            s
        });
        let authorize = |s: &mut Servers, cx: &mut Context<Servers>| {
            s.connections_reply(
                Ok(Reply::Authorization(Authorization {
                    authorization_url: "https://example.invalid/authorize".into(),
                    connection_request_id: "fixture".into(),
                })),
                cx,
            );
        };
        cx.update(|_, app| view.update(app, authorize));
        cx.run_until_parked();
        assert!(cx.debug_bounds("waiting-for-browser").is_some());
        let stop = cx.debug_bounds("stop-sign-in-wait").unwrap().center();
        cx.simulate_click(stop, Default::default());
        cx.run_until_parked();
        assert!(cx.debug_bounds("waiting-for-browser").is_none());
        for status in ["failed", "expired", "connected"] {
            cx.update(|_, app| {
                view.update(app, |s, cx| {
                    authorize(s, cx);
                    assert!(s.connections.as_ref().unwrap().notice.is_none());
                    s.connections_reply(
                        Ok(Reply::Status(RequestStatus {
                            status: status.into(),
                        })),
                        cx,
                    );
                    let view = s.connections.as_ref().unwrap();
                    assert_eq!(
                        view.notice.as_deref(),
                        (status == "connected").then_some("Connected")
                    );
                    if status != "connected" {
                        assert!(view.error.is_some());
                    }
                })
            });
            cx.run_until_parked();
            assert!(cx.debug_bounds("waiting-for-browser").is_none());
        }
    }

    #[gpui::test]
    fn manage_accounts_then_edit_filtered_permissions(cx: &mut TestAppContext) {
        let directory = tempfile::tempdir().unwrap();
        let (view, cx) = cx.add_window_view(|_, cx| {
            let mut s = Servers::with_settings(Runtime::new().unwrap(), Some(directory.path().join("servers.json")), cx);
            s.load = None;
            s.status = Status::Connected;
            s.chat = Some(Uuid::new_v4());
            s.show_connections(cx);
            let inventory = serde_json::from_value(json!({
                "providers":[
                    {"service":"mail","displayName":"Mail","connectionMode":"connect","authTypes":["api_key","oauth2"]},
                    {"service":"news","displayName":"News","connectionMode":"enable","authTypes":["no_auth"]},
                    {"service":"custom","displayName":"Custom","connectionMode":"add_credentials","authTypes":["custom_credential"]}
                ],
                "accounts":[{"id":"work","service":"mail","authType":"api_key","alias":"work","displayName":"Work mail","status":"active"},
                    {"id":"public","service":"news","authType":"no_auth","alias":"default","displayName":"","status":"active"}]
            })).unwrap();
            s.inventory_reply(Ok(inventory), cx);
            s
        });
        cx.simulate_resize(size(px(650.), px(660.)));
        cx.run_until_parked();
        assert!(cx.debug_bounds("chat-workspace").is_none());
        assert!(cx.debug_bounds("provider-mail").is_some());
        assert!(cx.debug_bounds("provider-news").is_some());
        assert!(cx.debug_bounds("provider-custom").is_some());
        let search = cx.debug_bounds("connections-search").unwrap().center();
        cx.simulate_click(search, Default::default());
        cx.simulate_input("Work");
        cx.run_until_parked();
        assert!(cx.debug_bounds("provider-mail").is_some());
        assert!(cx.debug_bounds("provider-news").is_none());
        assert!(cx.debug_bounds("provider-custom").is_none());

        cx.update(|_, app| {
            view.update(app, |s, cx| {
                let setup = serde_json::from_value(json!({"auth":[{"type":"api_key","fields":[
                    {"key":"key","label":"Key","required":true}
                ]}]}))
                .unwrap();
                s.connections_reply(
                    Ok(Reply::Setup {
                        service: "mail".into(),
                        name: "Mail".into(),
                        setup,
                    }),
                    cx,
                );
            })
        });
        cx.run_until_parked();
        assert!(cx.debug_bounds("account-actions-work").is_some());
        assert!(cx.debug_bounds("connection-field-0").is_none());
        let add = cx.debug_bounds("toggle-add-account").unwrap().center();
        cx.simulate_click(add, Default::default());
        cx.run_until_parked();
        assert!(cx.debug_bounds("connection-field-0").is_some());
        cx.update(|_, app| view.update(app, |s, cx| {
            let actions = serde_json::from_value(json!({
                "actions":[{"id":"mail.send","name":"send_mail","description":"Deliver a message to a recipient."},{"id":"mail.read","name":"Read mail"},
                    {"id":"mail.archive","name":"Archive mail"}],
                "allowed":["mail.read"]
            })).unwrap();
            s.connections_reply(Ok(Reply::Actions("work".into(), actions)), cx);
            let editor = s.connections.as_mut().unwrap().access.as_mut().unwrap();
            assert!(editor.actions.iter().any(|action| action.name == "Send mail"));
            editor.search = cx.new(|cx| TextInput::prefilled("Search tools", "recipient".into(), cx));
        }));
        cx.run_until_parked();
        assert!(cx.debug_bounds("grant-mail.read").is_none());
        let send = cx.debug_bounds("grant-mail.send").unwrap().center();
        cx.simulate_click(send, Default::default());
        cx.run_until_parked();
        let selection = |app: &gpui::App| {
            view.read(app)
                .connections
                .as_ref()
                .unwrap()
                .access
                .as_ref()
                .unwrap()
                .allowed
                .clone()
        };
        assert_eq!(
            cx.update(|_, app| selection(app)),
            BTreeSet::from(["mail.read".into(), "mail.send".into()])
        );
        let select_all = cx.debug_bounds("select-all-actions").unwrap().center();
        cx.simulate_click(select_all, Default::default());
        cx.run_until_parked();
        assert_eq!(
            cx.update(|_, app| selection(app)),
            BTreeSet::from([
                "mail.archive".into(),
                "mail.read".into(),
                "mail.send".into()
            ])
        );
        assert!(cx.debug_bounds("grant-mail.archive").is_none());
        let deselect_all = cx.debug_bounds("deselect-all-actions").unwrap().center();
        cx.simulate_click(deselect_all, Default::default());
        cx.run_until_parked();
        assert!(cx.update(|_, app| selection(app)).is_empty());
        assert!(cx.debug_bounds("save-account-actions").is_some());
    }

    #[gpui::test]
    fn search_finds_google_services_across_connection_methods(cx: &mut TestAppContext) {
        let directory = tempfile::tempdir().unwrap();
        let (_, cx) = cx.add_window_view(|_, cx| {
            let mut server = Servers::with_settings(
                Runtime::new().unwrap(),
                Some(directory.path().join("servers.json")),
                cx,
            );
            server.load = None;
            server.status = Status::Connected;
            server.show_connections(cx);
            server.inventory_reply(Ok(serde_json::from_value(json!({
                "providers": [
                    {"service":"gmail","displayName":"Gmail","connectionMode":"setup_oauth"},
                    {"service":"googledrive","displayName":"Google Drive","connectionMode":"connect"},
                    {"service":"notion_mcp","displayName":"Notion MCP","connectionMode":"connect"}
                ],
                "accounts":[]
            })).unwrap()), cx);
            server
        });
        cx.simulate_resize(size(px(1180.), px(745.)));
        cx.run_until_parked();
        let search = cx.debug_bounds("connections-search").unwrap().center();
        cx.simulate_click(search, Default::default());
        cx.simulate_input("Google");
        cx.run_until_parked();
        assert!(cx.debug_bounds("connect-google").is_none());
        assert!(cx.debug_bounds("provider-gmail").is_some());
        assert!(cx.debug_bounds("provider-googledrive").is_some());
        assert!(cx.debug_bounds("provider-notion_mcp").is_none());
        assert!(
            cx.debug_bounds("provider-googledrive").unwrap().top()
                < cx.debug_bounds("provider-gmail").unwrap().top()
        );
        let clear = cx.debug_bounds("clear-connection-search").unwrap().center();
        cx.simulate_click(clear, Default::default());
        cx.run_until_parked();
        assert!(cx.debug_bounds("provider-notion_mcp").is_some());
        assert!(cx.debug_bounds("provider-gmail").is_some());
    }

    #[gpui::test]
    fn google_setup_keeps_registration_help_separate_from_consent(cx: &mut TestAppContext) {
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
                        "auth": [{"type": "oauth2", "clientFields": [
                            {"key": "clientId", "label": "Client ID", "required": true},
                            {"key": "clientSecret", "label": "Client secret", "required": true, "secret": true}
                        ]}, {"type": "custom_credential"}],
                        "oauthClient": {
                            "configured": false,
                            "expectedRedirectUri": "http://localhost:4321/oauth/callback"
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
        assert!(cx.debug_bounds("connection-provider-help").is_none());
        assert!(cx.debug_bounds("copy-oauth-callback").is_none());
        assert!(cx.debug_bounds("connections-sign-in").is_none());
        assert!(cx.debug_bounds("connection-field-1").is_none());
        let setup = cx.debug_bounds("edit-local-oauth-client").unwrap().center();
        cx.simulate_click(setup, Default::default());
        cx.run_until_parked();
        assert!(cx.debug_bounds("open-google-clients").is_some());
        assert!(cx.debug_bounds("connection-provider-help").is_some());
        assert!(cx.debug_bounds("connection-field-1").is_some());
        let copy = cx.debug_bounds("copy-oauth-callback").unwrap().center();
        cx.simulate_click(copy, Default::default());
        cx.run_until_parked();
        cx.update(|_, app| {
            assert_eq!(
                app.read_from_clipboard()
                    .and_then(|item| item.text())
                    .as_deref(),
                Some("http://localhost:4321/oauth/callback")
            );
        });

        cx.update(|_, app| {
            view.update(app, |server, cx| {
                server.connections_reply(Ok(Reply::ClientSaved("gmail".into())), cx);
            })
        });
        cx.run_until_parked();
        assert!(cx.debug_bounds("connection-provider-help").is_none());
        assert!(cx.debug_bounds("connections-sign-in").is_some());
        assert!(cx.debug_bounds("copy-oauth-callback").is_none());
        assert!(cx.debug_bounds("connection-field-1").is_none());
    }

    #[gpui::test]
    fn automatic_oauth_hides_credentials_until_advanced_setup(cx: &mut TestAppContext) {
        let directory = tempfile::tempdir().unwrap();
        let (_, cx) = cx.add_window_view(|_, cx| {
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
                    service: "notion_mcp".into(),
                    name: "Notion MCP".into(),
                    setup: serde_json::from_value(json!({
                        "auth": [{"type": "oauth2", "clientFields": [
                            {"key": "clientId", "label": "Client ID", "required": true},
                        ]}],
                        "oauthClient": { "configured": false, "automatic": true, "local": true,
                            "expectedRedirectUri": "http://localhost:3000/oauth/callback" }
                    }))
                    .unwrap(),
                }),
                cx,
            );
            server
        });
        cx.simulate_resize(size(px(1180.), px(745.)));
        cx.run_until_parked();
        assert!(cx.debug_bounds("connections-sign-in").is_some());
        assert!(cx.debug_bounds("copy-oauth-callback").is_none());
        assert!(cx.debug_bounds("connection-field-0").is_none());
        let advanced = cx.debug_bounds("edit-local-oauth-client").unwrap().center();
        cx.simulate_click(advanced, Default::default());
        cx.run_until_parked();
        assert!(cx.debug_bounds("connection-field-0").is_some());
        assert!(cx.debug_bounds("copy-oauth-callback").is_some());
        assert!(cx.debug_bounds("open-google-clients").is_none());
        let cancel = cx.debug_bounds("edit-local-oauth-client").unwrap().center();
        cx.simulate_click(cancel, Default::default());
        cx.run_until_parked();
        assert!(cx.debug_bounds("connections-sign-in").is_some());
        assert!(cx.debug_bounds("connection-field-0").is_none());
    }
}
