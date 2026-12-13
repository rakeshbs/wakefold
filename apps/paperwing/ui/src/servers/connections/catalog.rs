//! Browse local services and manage accounts without losing the catalog search.
use super::*;
use crate::connection::connections::Provider;
use crate::theme::Palette;

impl Servers {
    pub(super) fn connection_catalog(&self, view: &ConnectionsView, cx: &mut Context<Self>) -> Div {
        let colors = crate::theme::palette(cx);
        let controls = row()
            .flex_none()
            .w_full()
            .max_w(px(1040.))
            .px_6()
            .pt_5()
            .pb_3()
            .gap_2()
            .child(
                search_field(&view.search, "clear-connection-search", colors, cx)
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
            return screen.when(view.inventory_request.is_some(), |screen| {
                screen.child(label("Loading connections…", text::UI, colors.muted).mx_6())
            });
        };
        let query = view.search.read(cx).text().trim().to_lowercase();
        let mut results = column().w_full().max_w(px(1040.)).px_6().pb_6();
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
        let connected_services: BTreeSet<_> = inventory
            .accounts
            .iter()
            .filter(|a| a.auth_type != "no_auth")
            .map(|a| a.service.as_str())
            .collect();
        let (connected, available): (Vec<_>, Vec<_>) = providers
            .into_iter()
            .partition(|p| connected_services.contains(p.service.as_str()));
        if !connected.is_empty() {
            let mut accounts = column()
                .rounded_lg()
                .border_1()
                .border_color(rgb(colors.border))
                .bg(rgb(colors.surface));
            for (index, provider) in connected.iter().enumerate() {
                accounts =
                    accounts.child(self.provider_row(index, provider, &inventory.accounts, cx));
            }
            results = results
                .child(heading(colors, "Connected services", text::TITLE).py_3())
                .child(accounts)
                .child(div().h(px(space::LG)));
        }
        let count = available.len();
        results = results.when(count > 0, |r| {
            r.child(heading(colors, "Browse services", text::TITLE).py_2())
        });
        if count == 0 && connected.is_empty() {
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
        } else if count > 0 {
            for (index, provider) in available.into_iter().take(view.limit).enumerate() {
                rows = rows.child(self.provider_row(index, provider, &inventory.accounts, cx));
            }
            let noun = if count == 1 { "service" } else { "services" };
            results = results
                .child(
                    label(
                        if count > view.limit {
                            format!("Showing {} of {count} {noun}", view.limit)
                        } else {
                            format!("{count} {noun}")
                        },
                        text::SMALL,
                        colors.secondary,
                    )
                    .pb_2(),
                )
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
        screen.child(scroll_pane(
            "connections-service-list",
            column()
                .id("catalog-scroll")
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .track_scroll(&view.catalog_scroll)
                .child(results.flex_none()),
            &view.catalog_scroll,
        ))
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
        let mut account_names = Vec::new();
        let mut needs_attention = false;
        let mut public_account = None;
        for account in accounts.iter().filter(|a| a.service == service) {
            if account.auth_type == "no_auth" {
                public_account = Some(account.id.clone());
            } else {
                account_names.push(account_name(account));
                needs_attention |= account.status != "active";
            }
        }
        let saved = account_names.len();
        let uses_api_key = mode == ConnectionMode::AddCredentials
            && provider.auth_types.iter().any(|kind| kind == "api_key");
        let method = match mode {
            ConnectionMode::Connect => "Sign in through your browser",
            ConnectionMode::SetupOAuth => "One-time setup, then browser sign-in",
            ConnectionMode::AddCredentials if uses_api_key => "API key required",
            ConnectionMode::AddCredentials => "Account details required",
            ConnectionMode::Enable => "No sign-in needed",
            ConnectionMode::Details => "Connection details",
        };
        let status = match (needs_attention, saved) {
            (true, _) => Some(("Needs attention".to_owned(), colors.warning)),
            (false, 0) => None,
            (false, 1) => Some(("Connected".to_owned(), colors.accent)),
            (_, count) => Some((format!("{count} accounts"), colors.accent)),
        };
        let caption = if account_names.is_empty() {
            provider.summary().unwrap_or_else(|| method.to_owned())
        } else {
            account_names.join(" · ")
        };
        let settings_service = service.clone();
        let settings_name = name.clone();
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
                    .child(service_mark(&service, &name, 38., colors))
                    .child(
                        column()
                            .min_w_0()
                            .flex_1()
                            .gap_1()
                            .child(
                                row()
                                    .gap_2()
                                    .child(
                                        heading(colors, name.clone(), text::BODY)
                                            .min_w_0()
                                            .truncate(),
                                    )
                                    .when_some(status, |row, (status, ink)| {
                                        row.child(status_label(status, ink))
                                    }),
                            )
                            .child(label(caption, text::SMALL, colors.secondary).truncate()),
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
                column()
                    .flex_none()
                    .items_end()
                    .gap_1()
                    .child(
                        hit(format!("provider-{service}"))
                            .flex_none()
                            .h(px(23.))
                            .px_2()
                            .gap_1()
                            .hover(move |b| b.bg(rgb(colors.tint)))
                            .child(label(button, text::UI, colors.text))
                            .child(Icon::Right.draw(12., colors.secondary))
                            .on_click(cx.listener(move |s, _, _, cx| {
                                if mode == ConnectionMode::Connect && saved == 0 {
                                    s.begin_sign_in(service.clone(), None, cx);
                                } else if saved == 0
                                    && mode == ConnectionMode::Enable
                                    && let Some(id) = &public_account
                                {
                                    s.show_account_actions(id.clone(), cx);
                                } else {
                                    s.open_connection_provider(service.clone(), name.clone(), cx);
                                }
                            })),
                    )
                    .when_some(provider.tools.as_ref(), |col, tools| {
                        col.child(
                            label(
                                if tools.count == 1 {
                                    "1 tool".to_owned()
                                } else {
                                    format!("{} tools", tools.count)
                                },
                                text::CAPTION,
                                colors.secondary,
                            )
                            .pr_2(),
                        )
                    }),
            )
    }
}

pub(super) fn service_mark(service: &str, name: &str, size: f32, colors: Palette) -> Div {
    let inks = [
        colors.artifact,
        colors.icon_blue,
        colors.accent,
        colors.icon_coral,
    ];
    let color_index = service.bytes().fold(0usize, |hash, b| {
        hash.wrapping_mul(31).wrapping_add(usize::from(b))
    });
    let ink = inks[color_index % inks.len()];
    let initials: String = name
        .split(|c: char| !c.is_alphanumeric())
        .filter_map(|word| word.chars().next())
        .take(2)
        .flat_map(char::to_uppercase)
        .collect();
    row()
        .flex_none()
        .size(px(size))
        .justify_center()
        .rounded_lg()
        .bg(gpui::rgba((ink << 8) | 0x20))
        .child(label(initials, size * 0.40, ink).font_weight(gpui::FontWeight::SEMIBOLD))
}

pub(super) fn status_label(text: String, ink: u32) -> Div {
    row()
        .flex_none()
        .gap_1()
        .rounded_full()
        .px_2()
        .py(px(2.))
        .bg(gpui::rgba((ink << 8) | 0x15))
        .child(dot(ink))
        .child(label(text, text::CAPTION, ink))
}

fn matches_service(provider: &Provider, query: &str) -> bool {
    provider.display_name.to_lowercase().contains(query)
        || provider.service.contains(query)
        || (provider.service == "gmail" && "google mail".contains(query))
}

pub(super) fn list_row(index: usize, colors: Palette) -> Div {
    row()
        .w_full()
        .min_w_0()
        .px_4()
        .py_3()
        .gap_2()
        .when(index > 0, |row| {
            row.border_t_1().border_color(rgb(colors.border))
        })
}
