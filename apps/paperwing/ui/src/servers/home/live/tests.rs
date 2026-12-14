use super::*;
use axum::{
    Json, Router,
    extract::Query,
    routing::{get, post},
};
use gpui::{TestAppContext, VisualTestContext};
use std::sync::atomic::{AtomicU64, Ordering};
use wakefold_chat_ui::{
    live::{Change, RefreshSchedule, Timing},
    schedules::{Cadence, now},
};

#[gpui::test]
fn home_follows_refresh_and_respects_history(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    cx.update(|app| app.set_reduce_motion(true));
    let runtime = Runtime::new().unwrap();
    let listener = runtime
        .block_on(tokio::net::TcpListener::bind("127.0.0.1:0"))
        .unwrap();
    let client = crate::connection::tests::http_fixture(listener.local_addr().unwrap()).unwrap();
    let latest = Arc::new(AtomicU64::new(1));
    let list = latest.clone();
    let refresh = latest.clone();
    let schedule = Arc::new(std::sync::Mutex::new(None::<RefreshSchedule>));
    let saved = schedule.clone();
    let id = Uuid::new_v4();
    let chat = Uuid::new_v4();
    #[derive(serde::Deserialize)]
    struct Version {
        revision: u64,
    }
    let router = Router::new()
        .route(
            "/live-dashboards",
            get(move || async move {
                Json(vec![Dashboard {
                    id,
                    chat,
                    title: "Visits".into(),
                    source: "catalog".into(),
                    updated: 100,
                    revision: list.load(Ordering::SeqCst),
                    error: None,
                    schedule: saved.lock().unwrap().clone(),
                    rules: Vec::new(),
                }])
            }),
        )
        .route(
            &format!("/live-dashboards/{id}"),
            get(|Query(Version { revision }): Query<Version>| async move {
                Json(Snapshot {
                    summary: None,
                    source_run: None,
                    revision,
                    updated: 100,
                    html: "<script>fetch('./input.json')</script>".into(),
                    input: format!(r#"{{"visits":{revision}}}"#),
                })
            }),
        )
        .route(
            &format!("/live-dashboards/{id}/schedule"),
            post(move |Json(change): Json<Change>| async move {
                let mut active = schedule.lock().unwrap();
                match change {
                    Change::Set { timing } => {
                        *active = Some(RefreshSchedule::new(timing, now()).unwrap())
                    }
                    Change::Pause => active.as_mut().unwrap().paused = true,
                    Change::Resume => active.as_mut().unwrap().paused = false,
                    Change::Remove => *active = None,
                }
            }),
        )
        .route(
            &format!("/live-dashboards/{id}/refresh"),
            post(move || async move {
                refresh.fetch_add(1, Ordering::SeqCst);
            }),
        );
    runtime.spawn(async move { axum::serve(listener, router).await.unwrap() });
    let dir = tempfile::tempdir().unwrap();
    let (view, cx) = cx.add_window_view(|_, cx| {
        let mut s = Servers::with_settings(runtime, Some(dir.path().join("settings.json")), cx);
        s.load = None;
        s.client = Some(client);
        s.show_home(cx);
        s
    });
    cx.simulate_resize(gpui::size(px(1280.), px(840.)));
    let wait = |cx: &mut VisualTestContext, revision, head| {
        for _ in 0..300 {
            cx.run_until_parked();
            if cx.update(|_, app| {
                let home = &view.read(app).home;
                home.live.boards.first().is_some_and(|b| b.revision == head)
                    && home
                        .document()
                        .is_some_and(|d| d.input == Some(format!(r#"{{"visits":{revision}}}"#)))
            }) {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("Home did not show r{revision} of {head}");
    };
    let click = |cx: &mut VisualTestContext, control: &'static str| {
        let bounds = cx
            .debug_bounds(control)
            .unwrap_or_else(|| panic!("No {control}"));
        cx.simulate_click(bounds.center(), Default::default());
        cx.run_until_parked();
    };
    wait(cx, 1, 1);
    let expect_schedule =
        |cx: &mut VisualTestContext, expected: fn(Option<&RefreshSchedule>) -> bool| {
            for _ in 0..300 {
                cx.run_until_parked();
                if cx
                    .update(|_, app| expected(view.read(app).home.live.boards[0].schedule.as_ref()))
                {
                    return;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            panic!("Schedule did not update");
        };
    click(cx, "live-schedule");
    click(cx, "live-save");
    expect_schedule(
        cx,
        |s| matches!(s.map(|s|&s.timing),Some(Timing::Interval {minutes}) if minutes.get()==15),
    );
    click(cx, "live-pause");
    expect_schedule(cx, |s| s.unwrap().paused);
    click(cx, "live-pause");
    expect_schedule(cx, |s| !s.unwrap().paused);
    click(cx, "live-schedule");
    click(cx, "live-mode-Weekly");
    click(cx, "live-save");
    expect_schedule(
        cx,
        |s| matches!(s.map(|s|&s.timing),Some(Timing::Calendar {calendar}) if calendar.cadence==Cadence::Weekly),
    );
    click(cx, "live-remove");
    expect_schedule(cx, |s| s.is_none());
    assert_eq!(latest.load(Ordering::SeqCst), 1);
    click(cx, "live-refresh");
    wait(cx, 2, 2);
    click(cx, "live-previous");
    wait(cx, 1, 2);
    latest.store(3, Ordering::SeqCst);
    cx.update(|_, app| view.read(app).home.live.wake.notify_one());
    wait(cx, 1, 3);
    click(cx, "live-latest");
    wait(cx, 3, 3);
    // Pin the same board twice. A fixed link to today's newest revision
    // must not silently turn into a following link on the next refresh.
    click(cx, "live-pin-latest");
    click(cx, "live-pin-r3");
    let fixed = format!("live-bookmark-{id}-r3").leak();
    let following = format!("live-bookmark-{id}-latest").leak();
    let reopen = |cx: &mut VisualTestContext| {
        cx.update(|_, app| {
            view.update(app, |s, cx| {
                s.home.leave();
                s.show_home(cx);
            })
        });
    };
    latest.store(4, Ordering::SeqCst);
    cx.update(|_, app| view.read(app).home.live.wake.notify_one());
    wait(cx, 3, 4);
    reopen(cx);
    wait(cx, 3, 4);
    click(cx, following);
    wait(cx, 4, 4);
    latest.store(5, Ordering::SeqCst);
    cx.update(|_, app| view.read(app).home.live.wake.notify_one());
    wait(cx, 5, 5);
    click(cx, fixed);
    wait(cx, 3, 5);
    latest.store(6, Ordering::SeqCst);
    cx.update(|_, app| view.read(app).home.live.wake.notify_one());
    wait(cx, 3, 6);
    click(cx, format!("live-unpin-{id}-r3").leak());
    reopen(cx);
    wait(cx, 6, 6);
    assert!(cx.debug_bounds(fixed).is_none());
    assert!(cx.debug_bounds(following).is_some());
    click(cx, "live-pin-latest");
    assert!(cx.debug_bounds(following).is_none());
    click(cx, format!("live-tab-{id}").leak());
    cx.update(|_, app| assert!(view.read(app).home.document().is_none()));
}
