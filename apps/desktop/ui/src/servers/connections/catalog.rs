//! Browse local services and manage accounts without losing the catalog search.
use super::*;
use crate::connection::connections::Provider;
use crate::theme::Palette;
use gpui::EntityInputHandler;

impl Servers {
    pub(super) fn connection_catalog(&self, view: &ConnectionsView, cx: &mut Context<Self>) -> Div {
        let colors = crate::theme::palette(cx);
        let controls = row()
            .flex_none()
            .w_full()
            .max_w(px(880.))
            .px_6()
            .pt_5()
            .pb_3()
            .gap_2()
            .child(
                search_field(&view.search, colors, cx)
                    .debug_selector(|| "connections-search".into())
                    .flex_1(),
            )
            .child(
                icon_button(
                    "connections-refresh",
                    Icon::Refresh,
                    "Refresh connections",
                    colors,
                )
                .hover(move |button| button.bg(rgb(colors.tint)))
                .on_click(cx.listener(|s, _, _, cx| s.refresh_connections(cx))),
            );
        let screen = column().flex_1().min_h_0().child(controls);
        let Some(inventory) = &view.inventory else {
            return screen;
        };
        let query = view.search.read(cx).text().trim().to_lowercase();
        let mut results = column().w_full().max_w(px(880.)).px_6().pb_6();
        let mut rows = column()
            .rounded_lg()
            .border_1()
            .border_color(rgb(colors.border))
            .bg(rgb(colors.surface));
        let mut providers: Vec<_> = inventory.providers.iter().collect();
        if !query.is_empty() {
            let matching_accounts: BTreeSet<_> = inventory
                .accounts
                .iter()
                .filter(|account| account.auth_type != "no_auth")
                .filter(|account| {
                    account.display_name.to_lowercase().contains(&query)
                        || account.alias.to_lowercase().contains(&query)
                })
                .map(|account| account.service.as_str())
                .collect();
            providers.retain(|p| {
                matches_service(p, &query) || matching_accounts.contains(p.service.as_str())
            });
            providers.sort_by_cached_key(|p| {
                let name = p.display_name.to_lowercase();
                if name == query || p.service == query {
                    0
                } else if name.starts_with(&query) || p.service.starts_with(&query) {
                    1
                } else {
                    2
                }
            });
        }
        let count = providers.len();
        if count == 0 {
            let message = if query.is_empty() {
                "No services available."
            } else {
                "No matches. Try another search."
            };
            results = results.child(column().items_center().py_6().child(label(
                message,
                text::BODY,
                colors.muted,
            )));
        } else {
            for (index, provider) in providers.into_iter().take(view.limit).enumerate() {
                rows = rows.child(self.provider_row(index, provider, &inventory.accounts, cx));
            }
            let noun = if count == 1 { "service" } else { "services" };
            results = results
                .child(label(format!("{count} {noun}"), text::SMALL, colors.secondary).pb_2())
                .child(rows);
        }
        if count > view.limit {
            results = results.child(row().justify_center().pt_3().child(
                connection_button("connections-more", "Show more", cx).on_click(cx.listener(
                    |s, _, _, cx| {
                        if let Some(view) = &mut s.connections {
                            view.limit += PAGE;
                            cx.notify();
                        }
                    },
                )),
            ));
        }
        screen.child(page_scroll("connections-service-list", results))
    }

    fn provider_row(
        &self,
        index: usize,
        provider: &Provider,
        accounts: &[Account],
        cx: &mut Context<Self>,
    ) -> Div {
        let colors = crate::theme::palette(cx);
        let name = provider.display_name.clone();
        let service = provider.service.clone();
        let mode = provider.connection_mode;
        let saved = accounts
            .iter()
            .filter(|a| a.auth_type != "no_auth" && a.service == service)
            .count();
        let uses_api_key = mode == ConnectionMode::AddCredentials
            && provider.auth_types.iter().any(|kind| kind == "api_key");
        let (icon, ink, method) = match mode {
            ConnectionMode::Connect => (Icon::External, colors.accent, "Browser sign-in"),
            ConnectionMode::SetupOAuth => {
                (Icon::External, colors.icon_blue, "One-time sign-in setup")
            }
            ConnectionMode::AddCredentials if uses_api_key => {
                (Icon::Gate, colors.artifact, "API key")
            }
            ConnectionMode::AddCredentials => (Icon::Gate, colors.artifact, "Provider credentials"),
            ConnectionMode::Enable => (Icon::Plug, colors.icon_coral, "No sign-in required"),
            ConnectionMode::Details => (Icon::Plug, colors.secondary, "Service details"),
        };
        let settings_service = service.clone();
        let settings_name = name.clone();
        let caption = match saved {
            0 => method.to_owned(),
            1 => "1 saved account".into(),
            n => format!("{n} saved accounts"),
        };
        let button = if saved > 0 {
            "Manage"
        } else if uses_api_key {
            "Add API key"
        } else {
            mode.label()
        };
        list_row(index, colors)
            .child(
                hit(format!("provider-settings-{service}"))
                    .flex_1()
                    .min_w_0()
                    .gap_3()
                    .hover(move |button| button.bg(rgb(colors.tint)))
                    .child(sidebar_icon(icon, ink))
                    .child(
                        column()
                            .min_w_0()
                            .flex_1()
                            .child(heading(colors, name.clone(), text::BODY).truncate())
                            .child(label(caption, text::SMALL, colors.muted)),
                    )
                    .on_click(cx.listener(move |s, _, _, cx| {
                        s.open_connection_provider(
                            settings_service.clone(),
                            settings_name.clone(),
                            cx,
                        )
                    })),
            )
            .child(
                connection_button(format!("provider-{service}"), button, cx).on_click(cx.listener(
                    move |s, _, _, cx| {
                        if mode == ConnectionMode::Connect && saved == 0 {
                            s.begin_sign_in(service.clone(), None, cx);
                        } else {
                            s.open_connection_provider(service.clone(), name.clone(), cx);
                        }
                    },
                )),
            )
    }
}

fn matches_service(provider: &Provider, query: &str) -> bool {
    provider.display_name.to_lowercase().contains(query)
        || provider.service.contains(query)
        || (provider.service == "gmail" && "google mail".contains(query))
}

pub(super) fn search_field(
    input: &Entity<TextInput>,
    colors: Palette,
    cx: &Context<Servers>,
) -> Div {
    row()
        .w_full()
        .min_w_0()
        .gap_2()
        .px_3()
        .py_1()
        .rounded_lg()
        .border_1()
        .border_color(rgb(colors.border))
        .bg(rgb(colors.surface))
        .child(Icon::Search.draw(16., colors.secondary))
        .child(div().flex_1().min_w_0().child(input.clone()))
        .when(!input.read(cx).text().is_empty(), |field| {
            let input = input.clone();
            field.child(
                icon_button(
                    "clear-connection-search",
                    Icon::Close,
                    "Clear search",
                    colors,
                )
                .on_click(move |_, window, cx| {
                    input.update(cx, |field, cx| {
                        let length = field.text().encode_utf16().count();
                        field.replace_text_in_range(Some(0..length), "", window, cx);
                        field.focus_handle(cx).focus(window, cx);
                    })
                }),
            )
        })
}

pub(super) fn list_row(index: usize, colors: Palette) -> Div {
    row()
        .w_full()
        .min_w_0()
        .px_3()
        .py_2()
        .gap_2()
        .when(index > 0, |row| {
            row.border_t_1().border_color(rgb(colors.border))
        })
}
