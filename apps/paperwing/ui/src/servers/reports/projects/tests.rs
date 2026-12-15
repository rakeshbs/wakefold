use super::*;
use axum::{
    Json, Router,
    routing::{get, post},
};
use gpui::{TestAppContext, VisualTestContext};

#[gpui::test]
fn create_edit_and_open_project(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    cx.update(|app| app.set_reduce_motion(true));
    let runtime = Runtime::new().unwrap();
    let listener = runtime
        .block_on(tokio::net::TcpListener::bind("127.0.0.1:0"))
        .unwrap();
    let client = crate::connection::tests::http_fixture(listener.local_addr().unwrap()).unwrap();
    let saved = Arc::new(std::sync::Mutex::new(Vec::<Project>::new()));
    let list = saved.clone();
    let save = saved.clone();
    let chat = Uuid::new_v4();
    let app = Router::new()
        .route(
            "/projects",
            get(move || async move { Json(list.lock().unwrap().clone()) }).post(
                move |Json(mut project): Json<Project>| async move {
                    project.revision += 1;
                    *save.lock().unwrap() = vec![project.clone()];
                    Json(project)
                },
            ),
        )
        .route(
            "/projects/sources",
            get(|| async {
                Json(vec![Source::Tool {
                    name: "tickets.read".into(),
                }])
            }),
        )
        .route(
            "/projects/{id}/files",
            get(|| async { Json(Vec::<FileLink>::new()) }),
        )
        .route(
            "/projects/{id}/chats",
            post(move || async move { Json(chat) }),
        )
        .route(
            "/schedules/sources",
            get(|| async {
                Json(vec![
                    Source::Prompt,
                    Source::Tool {
                        name: "tickets.read".into(),
                    },
                    Source::Tool {
                        name: "other.read".into(),
                    },
                ])
            }),
        );
    runtime.spawn(async move { axum::serve(listener, app).await.unwrap() });
    let dir = tempfile::tempdir().unwrap();
    let (view, cx) = cx.add_window_view(|_, cx| {
        let mut s = Servers::with_settings(runtime, Some(dir.path().join("settings.json")), cx);
        s.load = None;
        s.status = Status::Connected;
        s.client = Some(client);
        s.sidebar_expanded = Some(true);
        s
    });
    cx.simulate_resize(gpui::size(px(1380.), px(1080.)));
    let wait = |cx: &mut VisualTestContext, name: &'static str| {
        for _ in 0..300 {
            cx.run_until_parked();
            if let Some(bounds) = cx.debug_bounds(name) {
                return bounds;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        cx.update(|_, app| {
            let state = &view.read(app).reports.projects;
            panic!(
                "Missing {name}. Error {:?}, selected {:?}, editing {}, saving {}, entries {}",
                state.error,
                state.selected,
                state.draft.is_some(),
                state.saving.is_some(),
                state.entries.len()
            );
        })
    };
    let click = |cx: &mut VisualTestContext, name: &'static str| {
        let bounds = wait(cx, name);
        cx.simulate_click(bounds.center(), Default::default());
        cx.run_until_parked();
    };
    click(cx, "show-projects");
    click(cx, "project-new");
    click(cx, "project-icon-1");
    click(cx, "project-color-3");
    click(cx, "project-name");
    cx.simulate_input("Tickets");
    click(cx, "project-instructions");
    cx.simulate_input("Use short sentences");
    click(cx, "project-add-fact");
    click(cx, "fact-key-0");
    cx.simulate_input("Reopened");
    click(cx, "fact-value-0");
    cx.simulate_input("After closure");
    click(cx, "project-tool-0");
    click(cx, "project-save");
    wait(cx, "project-chat");
    let p = saved.lock().unwrap()[0].clone();
    assert_eq!(p.name, "Tickets");
    assert_eq!(p.color, Color::Purple);
    assert_eq!(p.icon, Symbol::Chart);
    click(cx, "project-manage");
    click(cx, "project-duplicate");
    wait(cx, "project-name");
    click(cx, "project-cancel");
    assert_eq!(p.instructions, "Use short sentences");
    assert_eq!(p.facts["Reopened"], "After closure");
    assert!(p.permits_tool("tickets.read"));
    click(cx, "project-settings");
    click(cx, "forget-0");
    click(cx, "project-save");
    wait(cx, "project-chat");
    assert!(saved.lock().unwrap()[0].facts.is_empty());
    click(cx, "project-schedule");
    click(cx, "choose-source");
    wait(cx, "schedule-source-1");
    assert!(cx.debug_bounds("schedule-source-2").is_none());
    cx.update(|_, app| {
        assert_eq!(
            view.read(app).reports.draft.as_ref().unwrap().project,
            Some(p.id)
        )
    });
    click(cx, "show-projects");
    click(cx, format!("project-open-{}", p.id).leak());
    click(cx, "project-chat");
    wait(cx, "chat-project");
    cx.update(|_, app| {
        let s = view.read(app);
        assert_eq!(s.chat, Some(chat));
        assert_eq!(
            s.chat_project(),
            Some(&Project {
                chats: [chat].into(),
                ..saved.lock().unwrap()[0].clone()
            })
        );
    });
}

#[gpui::test]
fn tree_limits_recent_projects_and_keeps_full_list(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    cx.update(|app| app.set_reduce_motion(true));
    let dir = tempfile::tempdir().unwrap();
    let (view, cx) = cx.add_window_view(|_, cx| {
        let mut s = Servers::with_settings(
            Runtime::new().unwrap(),
            Some(dir.path().join("settings.json")),
            cx,
        );
        s.load = None;
        s.client = None;
        s.sidebar_expanded = Some(true);
        for i in 1..=4 {
            s.reports.projects.upsert(Project {
                id: Uuid::from_u128(i),
                name: format!("Project {i}"),
                ..Default::default()
            });
        }
        s
    });
    cx.simulate_resize(gpui::size(px(1180.), px(745.)));
    cx.run_until_parked();
    let recent = |i| -> &'static str { format!("recent-project-{}", Uuid::from_u128(i)).leak() };
    let click = |cx: &mut VisualTestContext, id: &'static str| {
        let pt = cx
            .debug_bounds(id)
            .unwrap_or_else(|| panic!("missing {id}"))
            .center();
        cx.simulate_click(pt, Default::default());
        cx.run_until_parked();
    };
    assert!(cx.debug_bounds(recent(1)).is_none());
    assert!(cx.debug_bounds(recent(4)).unwrap().top() < cx.debug_bounds(recent(3)).unwrap().top());
    click(cx, recent(2));
    cx.update(|_, app| {
        assert_eq!(
            view.read(app).reports.projects.selected,
            Some(Uuid::from_u128(2))
        )
    });
    let dashboard = Uuid::new_v4();
    cx.update(|_, app| {
        view.update(app, |s, cx| {
            let state = &mut s.reports.projects;
            let chat = Uuid::new_v4();
            state.entries[1].chats.insert(chat);
            state.boards.push(wakefold_chat_ui::live::Dashboard {
                id: dashboard,
                chat,
                title: "Weekly".into(),
                source: "test".into(),
                revision: 1,
                updated: 0,
                error: None,
                schedule: None,
                rules: vec![],
            });
            cx.notify();
        })
    });
    cx.run_until_parked();
    click(cx, format!("overview-pin-dashboard-{dashboard}").leak());
    cx.update(|_, app| assert_eq!(view.read(app).profiles.project_pins.len(), 1));
    click(cx, "toggle-projects");
    assert!(cx.debug_bounds(recent(2)).is_none());
    click(cx, "show-projects");
    let card = |i| -> &'static str { format!("project-open-{}", Uuid::from_u128(i)).leak() };
    let top = |cx: &mut VisualTestContext, i| cx.debug_bounds(card(i)).unwrap().top();
    assert!(top(cx, 4) < top(cx, 1));
    click(cx, "project-alpha");
    assert!(top(cx, 1) < top(cx, 4));
    assert_eq!(top(cx, 1), top(cx, 2));
    cx.simulate_resize(gpui::size(px(850.), px(560.)));
    cx.run_until_parked();
    assert!(top(cx, 1) < top(cx, 2));
    click(cx, "project-search-input");
    cx.simulate_input("PROJECT 1");
    cx.run_until_parked();
    assert!(cx.debug_bounds(card(4)).is_none());
    click(cx, card(1));
    for (id, section) in [
        ("project-overview", Section::Overview),
        ("project-files", Section::Files),
        ("project-schedules", Section::Schedules),
        ("project-chats", Section::Chats),
    ] {
        click(cx, id);
        cx.update(|_, app| assert!(view.read(app).reports.projects.section == section));
    }
    click(cx, "projects-back");
    assert!(cx.debug_bounds(card(4)).is_none());
    click(cx, "clear-project-search");
    click(cx, "project-recent");
    assert!(top(cx, 4) < top(cx, 1));
    cx.simulate_resize(gpui::size(px(1380.), px(745.)));
    cx.run_until_parked();
    assert_eq!(top(cx, 4), top(cx, 2));
    assert!(top(cx, 4) < top(cx, 1));
    click(cx, card(1));
    click(cx, "toggle-projects");
    assert!(cx.debug_bounds(recent(1)).is_none());
    cx.update(|_, app| {
        view.update(app, |s, cx| {
            let mut changed = s.reports.projects.find(Uuid::from_u128(1)).unwrap().clone();
            changed.name = "Updated".into();
            s.reports.projects.upsert(changed);
            cx.notify();
        })
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds(recent(1)).unwrap().top() < cx.debug_bounds(recent(4)).unwrap().top());
    assert!(cx.debug_bounds(recent(2)).is_none());
}
