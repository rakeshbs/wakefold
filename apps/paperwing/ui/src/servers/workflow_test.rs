//! Three successive desktop sessions connect to a separately restarted TLS daemon.
use super::*;
use anyhow::{Context as _, ensure};
use gpui::{KeyBinding, TestAppContext, VisualTestContext, size};
use serde_json::{Value, json};
use std::{
    fs,
    path::Path,
    process::{Child, Command, Stdio},
    thread,
    time::{Duration, Instant},
};

const FIRST: &str = "Find the notebook price and record an approved review.";
const SECOND: &str = "What was the price?";
const ANSWER: &str = "The notebook costs 350 cents and its review was recorded.";
const DRIVER: &str = "servers::workflow_test::chat_window";
const TOKEN: &str = "desktop-chat-restart-fixture-token-7.2";

struct Process(Child);
impl Drop for Process {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}
fn until_file(path: &Path, process: &mut Process) -> Result<String> {
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(40) {
        if let Ok(text) = fs::read_to_string(path)
            && !text.is_empty()
        {
            return Ok(text);
        }
        ensure!(
            process.0.try_wait()?.is_none(),
            "process exited before {}",
            path.display()
        );
        thread::sleep(Duration::from_millis(30));
    }
    anyhow::bail!("timed out waiting for {}", path.display())
}
fn daemon_for(dir: &Path, test: &str) -> Result<Process> {
    let log = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join("daemon.log"))?;
    Ok(Process(
        Command::new(std::env::var_os("WAKEFOLD_TEST_DAEMON").context("Run remote.py")?)
            .args(["--exact", test, "--nocapture"])
            .env("WAKEFOLD_DAEMON_TEST_CONFIG", dir.join("daemon.json"))
            .stdout(Stdio::null())
            .stderr(log)
            .spawn()?,
    ))
}
fn window(dir: &Path, phase: &str) -> Result<Process> {
    Ok(Process(
        Command::new(std::env::current_exe()?)
            .args(["--exact", DRIVER, "--ignored", "--nocapture"])
            .env("WAKEFOLD_CHAT_TEST_DIR", dir)
            .env("WAKEFOLD_CHAT_TEST_PHASE", phase)
            .spawn()?,
    ))
}
#[test]
#[ignore = "runs desktop and daemon processes with TLS; use apps/paperwing/ui/tests/remote.py"]
fn reopen_chat_and_restart_daemon() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let d = dir.path();
    crate::connection::tests::certificates(d)?;
    fs::write(d.join("token"), TOKEN)?;
    let mut settings = json!({"state_directory":"state","bind":"127.0.0.1:0",
        "remote":{"certificate_chain":"leaf.pem","private_key":"server.key","token_file":"token"},
        "chat_titles":false,"defaults":{"model":"scripted-workflow-provider","max_model_turns":15,"token_budget":1000,
                    "tool_grants":{"orders.review":"require_approval"}}});
    fs::write(d.join("daemon.json"), serde_json::to_vec(&settings)?)?;
    let mut first_daemon = daemon_for(d, "tests::http_workflow_survives_daemon_restart")?;
    let address = until_file(&d.join("listen"), &mut first_daemon)?;
    let port = address.parse::<std::net::SocketAddr>()?.port();
    let mut profiles = Profiles::default();
    profiles.remember(Profile::remote_with_ca(
        "Test daemon",
        &format!("https://localhost:{port}"),
        Some(d.join("ca.pem")),
    )?);
    profiles.save(&d.join("servers.json"))?;
    ensure!(
        window(d, "start")?.0.wait()?.success(),
        "first desktop session failed"
    );
    let mut reopened = window(d, "reopen")?;
    until_file(&d.join("restored"), &mut reopened)?;
    drop(first_daemon);
    until_file(&d.join("disconnected"), &mut reopened)?;
    settings["bind"] = json!(address);
    fs::write(d.join("daemon.json"), serde_json::to_vec(&settings)?)?;
    fs::remove_file(d.join("listen"))?;
    let mut restarted = daemon_for(d, "tests::http_workflow_survives_daemon_restart")?;
    until_file(&d.join("listen"), &mut restarted)?;
    ensure!(
        reopened.0.wait()?.success(),
        "reopened desktop session failed"
    );
    ensure!(
        window(d, "finished")?.0.wait()?.success(),
        "final history verification failed"
    );
    Ok(())
}

fn wait(
    view: &Entity<Servers>,
    cx: &mut VisualTestContext,
    description: &str,
    predicate: impl Fn(&Servers) -> bool,
) {
    let start = Instant::now();
    loop {
        cx.run_until_parked();
        if cx.update(|_, app| predicate(view.read(app))) {
            return;
        }
        if start.elapsed() > Duration::from_secs(25) {
            cx.update(|_, app| {
                let s = view.read(app);
                panic!(
                    "Timed out waiting for {description}: {}, {:?}, {} runs, error {:?}",
                    s.status.label(),
                    s.chat,
                    s.runs.len(),
                    s.config_error
                );
            });
        }
        thread::sleep(Duration::from_millis(15));
    }
}
fn wait_control(cx: &mut VisualTestContext, selector: &'static str) {
    let start = Instant::now();
    loop {
        cx.run_until_parked();
        if cx.debug_bounds(selector).is_some() {
            return;
        }
        assert!(
            start.elapsed() < Duration::from_secs(25),
            "Missing {selector}"
        );
        thread::sleep(Duration::from_millis(20));
    }
}
fn click(cx: &mut VisualTestContext, selector: &str) {
    // GPUI's test frame takes a static selector. Each process clicks only a handful.
    let b = cx
        .debug_bounds(selector.to_owned().leak())
        .unwrap_or_else(|| panic!("missing {selector}"));
    cx.simulate_click(b.center(), Default::default());
    cx.run_until_parked();
}
fn send_in_new_chat(view: &Entity<Servers>, cx: &mut VisualTestContext, prompt: &str) {
    click(cx, "new-chat");
    wait(view, cx, "composer", Servers::can_send);
    click(cx, "composer");
    cx.simulate_input(prompt);
    cx.simulate_keystrokes("enter");
}

fn search(cx: &mut VisualTestContext, query: &str, expected: &'static str) {
    click(cx, "search-chats");
    cx.simulate_input(query);
    cx.run_until_parked();
    cx.executor().advance_clock(Duration::from_millis(250));
    wait_control(cx, expected);
}
fn ids(s: &Servers) -> Value {
    json!({"chat":s.chat,"tree":s.runs.iter().take(3).map(|r|(r.agent_id,r.run_id,r.spawned_by_run_id)).collect::<Vec<_>>()})
}

#[gpui::test]
#[ignore = "child process of reopen_chat_and_restart_daemon"]
fn chat_window(cx: &mut TestAppContext) {
    // The real daemon connection wakes GPUI from Tokio's I/O thread.
    cx.executor().allow_parking();
    let d = PathBuf::from(std::env::var_os("WAKEFOLD_CHAT_TEST_DIR").unwrap());
    let phase = std::env::var("WAKEFOLD_CHAT_TEST_PHASE").unwrap();
    cx.update(|a| {
        crate::input::bind(a);
        a.bind_keys([KeyBinding::new(
            "enter",
            crate::SendMessage,
            Some("TextInput"),
        )]);
    });
    let (v, cx) = cx.add_window_view(|_, cx| {
        let mut s =
            Servers::with_settings(Runtime::new().unwrap(), Some(d.join("servers.json")), cx);
        // GPUI's test platform has no Keychain. Use the same TLS client with a fixture credential.
        s.load = None;
        s.client = Some(Servers::client(&s.active, Some(TOKEN)).unwrap());
        s.watch(cx);
        s
    });
    cx.simulate_resize(size(px(1360.), px(900.)));
    wait(&v, cx, "server connection", |s| {
        matches!(s.status, Status::Connected)
    });
    if phase == "start" {
        let welcome = cx.debug_bounds("composer").unwrap();
        cx.update(|_, app| assert!(v.read(app).chats.is_empty()));
        cx.simulate_input(FIRST);
        cx.simulate_keystrokes("enter");
        cx.simulate_keystrokes("enter");
        wait(&v, cx, "two delegated children and an approval", |s| {
            s.runs.len() == 3
                && s.approvals.len() == 1
                && s.runs
                    .iter()
                    .any(|r| r.outcome.as_deref() == Some("350 cents"))
        });
        let footer = cx.debug_bounds("composer").unwrap();
        assert!(footer.top() > welcome.bottom());
        assert!(footer.top() >= cx.debug_bounds("conversation").unwrap().bottom());
        let child = cx.update(|window, app| {
            let server = v.read(app);
            assert_eq!(server.chats.len(), 1);
            assert!(
                server
                    .current_draft()
                    .unwrap()
                    .input
                    .focus_handle(app)
                    .is_focused(window)
            );
            server
                .runs
                .iter()
                .find(|r| r.task == "Read the price.")
                .unwrap()
                .run_id
        });
        // The price check has already left the live strip. Reopen its result
        // while the second agent is still waiting for approval.
        let root = cx.update(|_, app| v.read(app).runs[0].run_id);
        cx.executor().advance_clock(Duration::from_secs(1));
        cx.update(|window, app| {
            window.simulate_next_frame(app);
            window.draw(app).clear(app);
        });
        click(cx, &format!("activity-{root}"));
        click(cx, &format!("child-result-{child}"));
        assert!(cx.debug_bounds("child-panel").is_some());
        cx.update(|_, app| {
            let s = v.read(app);
            assert_eq!(s.run, Some(child));
            assert_eq!(s.runs[1].outcome.as_deref(), Some("350 cents"));
            fs::write(d.join("ids"), ids(s).to_string()).unwrap();
        });
        return;
    }
    let saved: Value = serde_json::from_slice(&fs::read(d.join("ids")).unwrap()).unwrap();
    wait(&v, cx, "saved chat", |s| s.runs.len() >= 3);
    cx.update(|_, app| assert_eq!(ids(v.read(app)), saved));
    if phase == "reopen" {
        assert!(cx.debug_bounds("child-panel").is_some());
        fs::write(d.join("restored"), "ok").unwrap();
        wait(&v, cx, "disconnect", |s| {
            matches!(s.status, Status::Reconnecting(_))
        });
        fs::write(d.join("disconnected"), "ok").unwrap();
        wait(&v, cx, "pending approval after restart", |s| {
            matches!(s.status, Status::Connected) && s.approvals.len() == 1
        });
        assert!(cx.debug_bounds("child-panel").is_some());
        let wait_id = cx.update(|_, app| {
            let s = v.read(app);
            assert_eq!(ids(s), saved);
            s.approvals[0].wait["id"].as_str().unwrap().to_owned()
        });
        click(cx, "stop");
        wait(&v, cx, "chat to pause", |s| s.runs[0].status == "paused");
        click(cx, "resume");
        wait(&v, cx, "the same approval to resume", |s| {
            s.runs[0].status == "waiting" && s.approvals[0].wait["id"] == wait_id
        });
        click(cx, &format!("approve-{wait_id}"));
        wait(&v, cx, "root and both children to finish", |s| {
            s.runs.iter().all(Run::finished) && s.approvals.is_empty()
        });
        click(cx, "close-child");
        click(cx, "composer");
        cx.simulate_input(SECOND);
        click(cx, "send");
    }
    wait(&v, cx, "follow-up on the same root", |s| {
        s.runs.len() == 4 && s.runs[3].outcome.as_deref() == Some("350 cents.")
    });
    cx.update(|_, app| {
        let s = v.read(app);
        assert_eq!(ids(s), saved);
        let root = &s.runs[0];
        assert_eq!(root.outcome.as_deref(), Some(ANSWER));
        assert_eq!(s.runs[3].agent_id, root.agent_id);
        assert_ne!(s.runs[3].run_id, root.run_id);
        assert_eq!(s.runs[3].task, SECOND);
        let children: Vec<_> = s
            .runs
            .iter()
            .filter(|r| r.spawned_by_run_id == Some(root.run_id))
            .collect();
        assert_eq!(children.len(), 2);
        assert_eq!(children[0].outcome.as_deref(), Some("350 cents"));
        assert_eq!(children[1].outcome.as_deref(), Some("reviewed"));
        assert!(s.profiles.pending_requests.is_empty());
        assert!(s.approvals.is_empty());
        if phase == "finished" {
            let client = s.client.as_ref().unwrap();
            s.runtime.block_on(async {
                let follow_up = &s.runs[3];
                let retry = client
                    .send_prompt(
                        s.chat.unwrap(),
                        Uuid::parse_str(&follow_up.run_key).unwrap(),
                        SECOND,
                        Default::default(),
                        &[],
                    )
                    .await
                    .unwrap();
                assert_eq!(retry, follow_up.run_id);
                let messages: Vec<Value> = client
                    .get(&format!("runs/{}/messages", root.run_id))
                    .await
                    .unwrap();
                assert_eq!(messages.len(), children.len());
                for child in children {
                    let matching: Vec<_> = messages
                        .iter()
                        .filter(|m| m["from_agent_id"] == child.agent_id)
                        .collect();
                    assert_eq!(matching.len(), 1);
                    let message = matching[0];
                    assert_eq!(message["message_kind"], "child_outcome");
                    assert_eq!(
                        message["payload"]["answer"].as_str(),
                        child.outcome.as_deref()
                    );
                    assert!(message["received_event_sequence"].is_number());
                }
            });
        }
    });
    if phase == "finished" {
        send_in_new_chat(&v, cx, "Record the review.");
        wait(&v, cx, "new chat approval", |s| {
            s.runs.len() == 1 && s.approvals.len() == 1
        });
        let wait_id = cx.update(|_, app| {
            v.read(app).approvals[0].wait["id"]
                .as_str()
                .unwrap()
                .to_owned()
        });
        click(cx, &format!("decline-{wait_id}"));
        wait(&v, cx, "declined review", |s| {
            s.approvals.is_empty() && s.runs[0].outcome.as_deref() == Some("Review declined.")
        });
    }
}

fn connected_window<'a>(
    d: &Path,
    address: &str,
    cx: &'a mut TestAppContext,
) -> (Entity<Servers>, &'a mut VisualTestContext) {
    let port = address.parse::<std::net::SocketAddr>().unwrap().port();
    let profile = Profile::remote("Test daemon", &format!("https://localhost:{port}")).unwrap();
    let mut profiles = Profiles::default();
    profiles.remember(profile.clone());
    profiles.save(&d.join("servers.json")).unwrap();
    cx.update(|app| {
        // These artifact workflows click the pane as soon as it opens.
        app.set_reduce_motion(true);
        crate::input::bind(app);
        app.bind_keys([KeyBinding::new(
            "enter",
            crate::SendMessage,
            Some("TextInput"),
        )]);
    });
    cx.add_window_view(|_, cx| {
        let mut s =
            Servers::with_settings(Runtime::new().unwrap(), Some(d.join("servers.json")), cx);
        s.load = None;
        s.client = Some(Daemon::new(&profile, Some(TOKEN), Some(&d.join("ca.pem"))).unwrap());
        s.watch(cx);
        s
    })
}

#[gpui::test]
#[ignore = "uses a separate TLS daemon; run remote.py"]
fn manage_mcp_and_download_revisions(cx: &mut TestAppContext) {
    // The real daemon connection wakes GPUI from Tokio's I/O thread.
    cx.executor().allow_parking();
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path();
    crate::connection::tests::certificates(d).unwrap();
    fs::write(d.join("token"), TOKEN).unwrap();
    fs::write(
        d.join("catalog_mcp.py"),
        include_str!("../../../daemon/tests/fixtures/catalog_mcp.py"),
    )
    .unwrap();
    let config = json!({"state_directory":"state","allow_mcp_configuration":true,"bind":"127.0.0.1:0",
        "remote":{"certificate_chain":"leaf.pem","private_key":"server.key","token_file":"token"},
        "chat_titles":false,"defaults":{"model":"scripted","max_model_turns":20,"token_budget":300}});
    fs::write(d.join("daemon.json"), config.to_string()).unwrap();
    let fixture = "tests::artifacts::artifact_publication_survives_daemon_crash";
    let mut process = daemon_for(d, fixture).unwrap();
    let address = until_file(&d.join("listen"), &mut process).unwrap();
    let (view, cx) = connected_window(d, &address, cx);
    cx.simulate_resize(size(px(1360.), px(1450.)));
    wait(&view, cx, "connected", |s| {
        matches!(s.status, Status::Connected)
    });
    click(cx, "mcp-servers");
    wait_control(cx, "new-mcp");
    click(cx, "new-mcp");
    let python = std::env::var("WAKEFOLD_TEST_PYTHON").expect("Run remote.py");
    for (selector, value) in [("mcp-name", "catalog"), ("mcp-command", python.as_str())] {
        click(cx, selector);
        cx.simulate_input(value);
    }
    click(cx, "add-arg");
    click(cx, "mcp-arg-0");
    cx.simulate_input("catalog_mcp.py");
    click(cx, "discover-mcp");
    wait_control(cx, "expose-lookup.price");
    assert!(cx.debug_bounds("expose-private_notes").is_some());
    click(cx, "expose-lookup.price");
    click(cx, "grant-allow-0");
    click(cx, "save-mcp");
    wait_control(cx, "edit-catalog");
    let saved: Value = serde_json::from_slice(&fs::read(d.join("daemon.json")).unwrap()).unwrap();
    assert_eq!(
        saved["defaults"]["tool_grants"]["catalog.lookup_price"],
        "allow"
    );
    click(cx, "edit-catalog");
    wait(&view, cx, "edit saved catalog", |s| {
        s.mcp.as_ref().is_some_and(|m| m.editor.is_some())
    });
    click(cx, "grant-approval-0");
    click(cx, "save-mcp");
    wait_control(cx, "edit-catalog");
    wait(&view, cx, "saved approval grant", |s| {
        s.mcp.as_ref().is_some_and(|m| m.editor.is_none())
            && serde_json::from_slice::<Value>(&fs::read(d.join("daemon.json")).unwrap()).unwrap()["defaults"]
                ["tool_grants"]["catalog.lookup_price"]
                == "require_approval"
    });
    // Keep the same ephemeral TLS address across restarts.
    let mut saved: Value =
        serde_json::from_slice(&fs::read(d.join("daemon.json")).unwrap()).unwrap();
    assert_eq!(
        saved["defaults"]["tool_grants"]["catalog.lookup_price"],
        "require_approval"
    );
    saved["bind"] = json!(address);
    fs::write(d.join("daemon.json"), saved.to_string()).unwrap();
    let restart = |process: Process, cx: &mut VisualTestContext| {
        drop(process);
        wait(&view, cx, "daemon disconnect", |s| {
            matches!(s.status, Status::Reconnecting(_))
        });
        fs::remove_file(d.join("listen")).unwrap();
        let mut next = daemon_for(d, fixture).unwrap();
        until_file(&d.join("listen"), &mut next).unwrap();
        wait(&view, cx, "daemon reconnect", |s| {
            matches!(s.status, Status::Connected)
        });
        next
    };
    let configured = restart(process, cx);
    wait_control(cx, "schema-catalog-lookup.price");
    click(cx, "schema-catalog-lookup.price");
    send_in_new_chat(&view, cx, "Publish two revisions of the inventory report.");
    wait(&view, cx, "child MCP approval", |s| {
        s.runs.len() == 2 && s.approvals.len() == 1
    });
    let (wait_id, child_id) = cx.update(|_, app| {
        let s = view.read(app);
        let approval = &s.approvals[0];
        assert_eq!(
            approval.wait["on"]["ToolApproval"]["tool_name"],
            "catalog.lookup_price"
        );
        assert_eq!(s.runs[1].agent_id, approval.agent_id);
        (
            approval.wait["id"].as_str().unwrap().to_owned(),
            approval.agent_id,
        )
    });
    let running = restart(configured, cx);
    cx.update(|_, app| assert_eq!(view.read(app).approvals[0].agent_id, child_id));
    click(cx, &format!("approve-{wait_id}"));
    wait(&view, cx, "two published revisions", |s| {
        s.artifacts.revisions.len() == 2 && s.runs.iter().all(Run::finished)
    });
    assert!(cx.debug_bounds("Download-1-1").is_some());
    click(cx, "reference-artifact");
    click(cx, "reference-1-2");
    cx.update(|_, app| {
        let servers = view.read(app);
        let input = servers.current_draft().unwrap().input.read(app);
        let file = servers
            .artifacts
            .revisions
            .iter()
            .find(|f| f.revision == 2)
            .unwrap();
        assert!(
            input
                .text()
                .contains(&format!("[{} (artifact 1, revision 2)]", file.filename))
        );
    });
    click(cx, "view-1-1");
    wait(&view, cx, "first CSV preview", |s| {
        s.dock.preview_text(1, 1) == Some("item,quantity\nnotebook,4\n")
    });
    assert!(
        cx.debug_bounds("composer").unwrap().right()
            <= cx.debug_bounds("workspace-panel").unwrap().left()
    );
    click(cx, "tab-artifacts");
    click(cx, "view-1-2");
    wait(&view, cx, "second CSV preview", |s| {
        s.dock.preview_text(1, 2) == Some("item,quantity\nnotebook,6\n")
    });
    click(cx, "tab-file-1-1");
    cx.update(|_, app| assert_eq!(view.read(app).dock.active, Some(Panel::File(1, 1))));
    click(cx, "tab-artifacts");
    let _restarted = restart(running, cx);
    assert_eq!(
        fs::read_to_string(d.join("catalog-calls.jsonl"))
            .unwrap()
            .lines()
            .count(),
        1
    );
    for (revision, quantity) in [(1, 4), (2, 6)] {
        let dest = d.join(format!("saved-{revision}.csv"));
        click(cx, &format!("Download-1-{revision}"));
        assert!(cx.did_prompt_for_new_path());
        cx.simulate_new_path_selection(|_| Some(dest.clone()));
        wait(&view, cx, "download", |_| dest.exists());
        assert_eq!(
            fs::read_to_string(dest).unwrap(),
            format!("item,quantity\nnotebook,{quantity}\n")
        );
    }
    click(cx, "new-chat");
    wait(&view, cx, "blank chat", Servers::can_send);
    search(cx, "REPORT.csv", "search-artifact-1-1");
    assert!(cx.debug_bounds("search-artifact-1-2").is_some());
    click(cx, "search-artifact-1-1");
    wait(&view, cx, "searched revision", |s| {
        s.dock.active == Some(Panel::File(1, 1))
            && s.dock.preview_text(1, 1) == Some("item,quantity\nnotebook,4\n")
    });
}

#[gpui::test]
#[ignore = "uses the real local daemon; run local-daemon-macos.py"]
fn select_local_computer(cx: &mut TestAppContext) {
    // The real daemon connection wakes GPUI from Tokio's I/O thread.
    cx.executor().allow_parking();
    let directory = PathBuf::from(
        std::env::var_os("WAKEFOLD_CONFIG_DIR")
            .expect("the macOS test supplies a temporary profile"),
    );
    let settings = directory.join("servers.json");
    assert!(!settings.exists() && !directory.join("daemon.json").exists());
    let mut profiles = Profiles::default();
    let remote = Profile::remote("Remote fixture", "https://localhost:9999").unwrap();
    profiles.remember(remote.clone());
    profiles.save(&settings).unwrap();
    let (view, cx) = cx.add_window_view(|_, cx| Servers::new(Runtime::new().unwrap(), cx));
    cx.simulate_resize(size(px(1180.), px(745.)));
    wait(&view, cx, "saved remote selection", |s| {
        s.active.url == remote.url && matches!(s.status, Status::Attention(_))
    });
    assert!(!settings.with_file_name("daemon-start.lock").exists());
    click(cx, "profile-0");
    wait(&view, cx, "local daemon", |s| {
        s.active.url == LOCAL && matches!(s.status, Status::Connected)
    });
    assert_eq!(
        Profiles::load(&settings).unwrap().selected.as_deref(),
        Some(LOCAL)
    );
}

#[gpui::test]
#[ignore = "uses a separate TLS daemon; run remote.py"]
fn read_and_revise_a_pdf_after_restart(cx: &mut TestAppContext) {
    use gpui::{MouseButton, point};
    cx.executor().allow_parking();
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path();
    crate::connection::tests::certificates(d).unwrap();
    fs::write(d.join("token"), TOKEN).unwrap();
    let mut config = json!({"state_directory":"state","bind":"127.0.0.1:0",
        "remote":{"certificate_chain":"leaf.pem","private_key":"server.key","token_file":"token"},
        "chat_titles":false,"defaults":{"model":"report-test","max_model_turns":8,"token_budget":100}});
    let settings = d.join("daemon.json");
    fs::write(&settings, config.to_string()).unwrap();
    let fixture = "tests::pdf::published_reports_survive_restart_and_targeted_edits";
    let mut daemon = daemon_for(d, fixture).unwrap();
    let address = until_file(&d.join("listen"), &mut daemon).unwrap();
    let (servers, cx) = connected_window(d, &address, cx);
    cx.simulate_resize(size(px(1300.), px(720.)));
    wait(&servers, cx, "connected", |s| {
        matches!(s.status, Status::Connected)
    });
    send_in_new_chat(&servers, cx, "Create a two-page library attendance report.");
    wait(&servers, cx, "first PDF", |s| {
        s.dock.active == Some(Panel::File(1, 1)) && s.can_send()
    });
    wait_control(cx, "pdf-reader");
    let reader = |rev, cx: &mut VisualTestContext| {
        let start = Instant::now();
        loop {
            cx.run_until_parked();
            if let Some(view) = cx.update(|_, app| servers.read(app).dock.pdf_document(1, rev, app))
            {
                return view;
            }
            assert!(
                start.elapsed() < Duration::from_secs(20),
                "PDF revision {rev} never opened"
            );
            thread::sleep(Duration::from_millis(15));
        }
    };
    let pdf = reader(1, cx);
    cx.update(|_, app| {
        pdf.update(app, |v, cx| {
            v.go_to_page(1, cx);
            v.toggle_area_mode(cx);
        })
    });
    cx.run_until_parked();
    let mid = cx.debug_bounds("pdf-reader").unwrap().center();
    cx.simulate_mouse_down(mid, MouseButton::Left, Default::default());
    let end = mid + point(px(40.), px(15.));
    cx.simulate_mouse_move(end, MouseButton::Left, Default::default());
    cx.simulate_mouse_up(end, MouseButton::Left, Default::default());
    cx.run_until_parked();
    cx.update(|_, app| {
        let text = servers
            .read(app)
            .current_draft()
            .unwrap()
            .input
            .read(app)
            .text();
        assert!(
            text.contains("artifact 1, revision 1") && text.contains("page 2"),
            "unexpected reference: {text}"
        );
    });
    drop(daemon);
    wait(&servers, cx, "daemon stopped", |s| {
        matches!(s.status, Status::Reconnecting(_))
    });
    config["bind"] = json!(address);
    fs::write(&settings, config.to_string()).unwrap();
    fs::remove_file(d.join("listen")).unwrap();
    let mut restarted = daemon_for(d, fixture).unwrap();
    until_file(&d.join("listen"), &mut restarted).unwrap();
    wait(&servers, cx, "daemon returned", Servers::can_send);
    // Selecting a region focuses the composer and leaves the caret after the reference.
    cx.simulate_input("On page two, move the proposed Saturday opening time to 9 am.");
    click(cx, "send");
    wait(&servers, cx, "revised PDF", |s| {
        s.dock.active == Some(Panel::File(1, 2)) && s.can_send()
    });
    let edited = reader(2, cx);
    assert_ne!(pdf.entity_id(), edited.entity_id());
    assert!(cx.debug_bounds("tab-file-1-1").is_none());
    click(cx, "reference-artifact");
    click(cx, "view-1-1");
    cx.update(|_, app| assert_eq!(servers.read(app).dock.active, Some(Panel::File(1, 1))));
}

#[gpui::test]
#[ignore = "uses a separate TLS daemon; run remote.py"]
fn send_binary_attachments(cx: &mut TestAppContext) {
    use gpui::{ExternalPaths, FileDropEvent};
    cx.executor().allow_parking();
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path();
    crate::connection::tests::certificates(d).unwrap();
    fs::write(d.join("token"), TOKEN).unwrap();
    let mut config = json!({"state_directory":"state","bind":"127.0.0.1:0",
        "remote":{"certificate_chain":"leaf.pem","private_key":"server.key","token_file":"token"},
        "chat_titles":false,"defaults":{"model":"test","max_model_turns":8,"token_budget":100}});
    fs::write(d.join("daemon.json"), config.to_string()).unwrap();
    let fixture = "tests::attachments::upload_resume_and_retry";
    let mut daemon = daemon_for(d, fixture).unwrap();
    let address = until_file(&d.join("listen"), &mut daemon).unwrap();
    let (servers, cx) = connected_window(d, &address, cx);
    cx.simulate_resize(size(px(1080.), px(720.)));
    wait(&servers, cx, "connected", |s| {
        matches!(s.status, Status::Connected)
    });
    click(cx, "new-chat");
    wait(&servers, cx, "draft", Servers::can_send);
    let note = d.join("private notes.txt");
    let binary = d.join("sales.xlsx");
    fs::write(&note, "SECRET").unwrap();
    fs::write(&binary, [0, 255, 190, 45]).unwrap();
    fs::OpenOptions::new()
        .write(true)
        .open(&binary)
        .unwrap()
        .set_len(100_000_000)
        .unwrap();
    click(cx, "attach-files");
    assert!(cx.cx.did_prompt_for_paths());
    cx.cx.simulate_path_prompt_response(|options| {
        assert!(options.files && options.multiple && !options.directories);
        Some(vec![note, binary.clone()])
    });
    wait_control(cx, "remove-attachment-1");
    click(cx, "remove-attachment-1");
    assert!(cx.debug_bounds("attachment-1").is_none());
    let position = cx.debug_bounds("composer").unwrap().center();
    cx.simulate_event(FileDropEvent::Entered {
        position,
        paths: ExternalPaths([binary].into_iter().collect()),
    });
    cx.simulate_event(FileDropEvent::Submit { position });
    wait_control(cx, "attachment-1");
    assert!(!d.join("state/attachment-uploads").exists());
    click(cx, "composer");
    cx.simulate_input("Read the note");
    click(cx, "send");
    wait_control(cx, "cancel-upload");
    click(cx, "cancel-upload");
    wait(&servers, cx, "cancelled transfer", Servers::can_send);
    assert!(cx.debug_bounds("attachment-1").is_some());
    assert!(cx.update(|_, app| servers.read(app).runs.is_empty()));
    click(cx, "send");
    wait(&servers, cx, "uploaded files", |s| {
        s.can_send()
            && s.runs
                .first()
                .is_some_and(|r| r.outcome.as_deref() == Some("Read one of 2 files"))
    });
    assert!(cx.debug_bounds("attachment-0").is_none());
    wait_control(cx, "sent-attachment-1-1");
    let check = |s: &Servers| {
        assert_eq!(s.runs.len(), 1);
        let run = &s.runs[0];
        assert_eq!(run.task, "Read the note");
        let files = &run.turn_context.as_ref().unwrap().attachments;
        assert_eq!(files.len(), 2);
        assert_eq!(files[1].size_bytes, 100_000_000);
        assert_eq!(files[1].name, "sales.xlsx");
        assert_eq!(
            files[1].mime_type,
            "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet"
        );
        let target = d
            .join(format!(
                "state/workspaces/{}/agents/{}",
                s.chat.unwrap(),
                run.agent_id
            ))
            .join(&files[1].path);
        assert_eq!(fs::metadata(&target).unwrap().len(), 100_000_000);
        let mut signature = [0; 4];
        std::io::Read::read_exact(&mut fs::File::open(target).unwrap(), &mut signature).unwrap();
        assert_eq!(signature, [0, 255, 190, 45]);
        assert!(s.profiles.pending_requests.is_empty());
        let profile = fs::read_to_string(d.join("servers.json")).unwrap();
        assert!(!profile.contains("private notes.txt") && !profile.contains("sales.xlsx"));
    };
    cx.update(|_, app| check(servers.read(app)));
    drop(daemon);
    wait(&servers, cx, "daemon stopped", |s| {
        matches!(s.status, Status::Reconnecting(_))
    });
    config["bind"] = json!(address);
    fs::write(d.join("daemon.json"), config.to_string()).unwrap();
    fs::remove_file(d.join("listen")).unwrap();
    let mut restarted = daemon_for(d, fixture).unwrap();
    until_file(&d.join("listen"), &mut restarted).unwrap();
    wait(&servers, cx, "daemon returned", Servers::can_send);
    cx.update(|_, app| check(servers.read(app)));
    click(cx, "new-chat");
    wait(&servers, cx, "blank chat", Servers::can_send);
    search(cx, "ONE of 2", "search-reply-1");
    click(cx, "search-reply-1");
    wait_control(cx, "matched-turn-1");
    cx.update(|_, app| check(servers.read(app)));
    search(cx, "sales.xlsx", "search-attachment-1-1");
    click(cx, "search-attachment-1-1");
    wait_control(cx, "sent-attachment-1-1");
    search(cx, "Read the", "search-prompt-1");
    click(cx, "clear-history-search");
    assert!(cx.debug_bounds("search-prompt-1").is_none());
    search(cx, "one of 2", "search-reply-1");
    cx.update(|_, app| {
        servers.update(app, |s, cx| {
            s.connect(
                Profile::remote("Other server", "https://other.example:8700").unwrap(),
                cx,
            );
            assert!(s.history.is_none() && s.chats.is_empty());
            assert!(s.conversation.transcript.matched_turn.is_none());
        })
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("search-reply-1").is_none());
}

#[gpui::test]
#[ignore = "uses a separate TLS daemon; run remote.py"]
fn compare_and_choose_with_the_keyboard(cx: &mut TestAppContext) {
    use gpui::test::TestWindowExt;
    use wakefold_chat_ui::Block;
    cx.executor().allow_parking();
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path();
    crate::connection::tests::certificates(d).unwrap();
    fs::write(d.join("token"), TOKEN).unwrap();
    let config = json!({"state_directory":"state","bind":"127.0.0.1:0","chat_titles":false,
        "remote":{"certificate_chain":"leaf.pem","private_key":"server.key","token_file":"token"},
        "defaults":{"model":"ui-test","max_model_turns":12,"token_budget":100}});
    fs::write(d.join("daemon.json"), config.to_string()).unwrap();
    let mut daemon = daemon_for(
        d,
        "tests::chat_ui::choice_resumes_the_same_run_after_restart",
    )
    .unwrap();
    let addr = until_file(&d.join("listen"), &mut daemon).unwrap();
    let (view, cx) = connected_window(d, &addr, cx);
    cx.simulate_resize(size(px(1300.), px(900.)));
    wait(&view, cx, "connected", |s| {
        matches!(s.status, Status::Connected)
    });
    send_in_new_chat(&view, cx, "Compare forecasts and let me choose.");
    wait(&view, cx, "initial comparison", |s| {
        s.runs.first().is_some_and(|r|matches!(r.ui_blocks.as_slice(),[Block::Comparison{comparison}] if comparison.rows.is_empty()))
    });
    fs::write(d.join("more"), "").unwrap();
    wait(
        &view,
        cx,
        "updated comparison and open question",
        |s| matches!(s.runs[0].ui_blocks.as_slice(),[Block::Comparison{comparison},Block::Choice{selected:None,..}] if comparison.rows.len()==1),
    );
    let (chat, wait_id) = cx.update(|_, app| {
        let server = view.read(app);
        let run = &server.runs[0];
        assert_eq!(server.phase(run).label(), "Waiting for your choice");
        let Block::Choice { wait_id, .. } = &run.ui_blocks[1] else {
            unreachable!()
        };
        (server.chat.unwrap(), wait_id.clone())
    });
    let key = gpui::SharedString::from(format!("choice-{wait_id}-low"));
    let focused = |cx: &mut VisualTestContext| {
        cx.update(|window, _| window.find(key.clone()).focused() == Some(true))
    };
    for _ in 0..12 {
        if focused(cx) {
            break;
        }
        cx.update(|window, app| window.focus_next(app));
        cx.run_until_parked();
    }
    assert!(focused(cx), "the choice belongs to the keyboard tab order");
    let enter = gpui::Keystroke::parse("enter").unwrap();
    cx.simulate_event(gpui::KeyDownEvent {
        keystroke: enter.clone(),
        is_held: false,
        prefer_character_input: false,
    });
    cx.simulate_event(gpui::KeyUpEvent { keystroke: enter });
    wait(&view, cx, "answered choice and next model response", |s| {
        s.runs[0].outcome.as_deref() == Some("Using the conservative forecast.")
            && matches!(&s.runs[0].ui_blocks[1],Block::Choice{selected:Some(id),..} if id=="low")
    });
    let theme = cx.update(|_, app| crate::theme::current(app));
    click(cx, "toggle-theme");
    cx.update(|window, app| {
        assert_ne!(theme, crate::theme::current(app));
        assert!(
            window.try_find(key).is_none(),
            "an answered choice displays a receipt"
        );
    });
    click(cx, "new-chat");
    wait(&view, cx, "empty new chat", |s| {
        s.chat != Some(chat) && s.runs.is_empty()
    });
    click(cx, &format!("chat-{chat}"));
    wait_control(cx, format!("choice-receipt-{wait_id}").leak());
    cx.update(|_,app|{
        let run=&view.read(app).runs[0];
        assert!(matches!(run.ui_blocks.as_slice(),[Block::Comparison {comparison},Block::Choice{selected:Some(id),..}] if comparison.rows.len()==1 && id=="low"));
    });
}

#[gpui::test]
#[ignore = "uses a separate TLS daemon; run remote.py"]
fn schedule_and_open_private_report(cx: &mut TestAppContext) {
    use wakefold_chat_ui::schedules::{Cadence, State as ReportState, Status as ScheduleStatus};
    cx.executor().allow_parking();
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path();
    crate::connection::tests::certificates(d).unwrap();
    fs::write(d.join("token"), TOKEN).unwrap();
    fs::write(d.join("daemon.json"), json!({"state_directory":"state","bind":"127.0.0.1:0",
        "remote":{"certificate_chain":"leaf.pem","private_key":"server.key","token_file":"token"},
        "chat_titles":false,"defaults":{"model":"scripted-workflow-provider","max_model_turns":8,"token_budget":100}}).to_string()).unwrap();
    let mut process = daemon_for(d, "tests::http_workflow_survives_daemon_restart").unwrap();
    let address = until_file(&d.join("listen"), &mut process).unwrap();
    let (v, cx) = connected_window(d, &address, cx);
    cx.simulate_resize(size(px(1280.), px(900.)));
    wait(&v, cx, "server", |s| matches!(s.status, Status::Connected));
    click(cx, "show-schedules");
    click(cx, "new-schedule");
    click(cx, "schedule-title");
    cx.simulate_input("Weekly prices");
    click(cx, "schedule-prompt");
    cx.simulate_input("Weekly price check");
    click(cx, "schedule-Weekly");
    click(cx, "choose-source");
    wait_control(cx, "schedule-source-1");
    click(cx, "schedule-source-1");
    click(cx, "save-schedule");
    wait(&v, cx, "scheduled report", |s| {
        s.reports.schedules.len() == 1
    });
    let id = cx.update(|_, app| {
        let s = &v.read(app).reports.schedules[0].spec;
        assert_eq!(s.title, "Weekly prices");
        assert_eq!(s.prompt, "Weekly price check");
        assert_eq!(s.calendar.cadence, Cadence::Weekly);
        assert_eq!(s.source.label(), "orders.lookup");
        s.id
    });
    click(cx, &format!("Pause-{id}"));
    wait(&v, cx, "paused schedule", |s| {
        s.reports.schedules[0].status == ScheduleStatus::Paused
    });
    click(cx, &format!("Resume-{id}"));
    wait(&v, cx, "resumed schedule", |s| {
        s.reports.schedules[0].status == ScheduleStatus::Active
    });
    click(cx, &format!("Run now-{id}"));
    click(cx, "reports-Inbox");
    wait(&v, cx, "inbox item", |s| {
        s.chats
            .iter()
            .any(|c| c.group() == history::Group::Attention)
    });
    let chat = cx.update(|_, app| v.read(app).chats[0].chat_id);
    click(cx, &format!("inbox-{chat}"));
    wait(&v, cx, "approval", |s| {
        s.approvals.len() == 1 && s.conversation.is_loaded()
    });
    let approval = cx.update(|_, app| {
        v.read(app).approvals[0].wait["id"]
            .as_str()
            .unwrap()
            .to_owned()
    });
    click(cx, &format!("approve-{approval}"));
    wait(&v, cx, "tool result", |s| {
        s.runs
            .first()
            .is_some_and(|r| r.outcome.as_deref() == Some("350 cents"))
    });
    click(cx, "show-schedules");
    click(cx, "reports-Inbox");
    wait(&v, cx, "report in inbox", |s| {
        s.reports.schedules[0]
            .history
            .first()
            .is_some_and(|r| r.state == ReportState::Completed)
    });
    click(cx, &format!("open-report-{chat}"));
    wait(&v, cx, "opened report", |s| {
        s.chat_visible() && s.chat == Some(chat)
    });
    click(cx, "show-schedules");
    click(cx, &format!("cancel-schedule-{id}"));
    click(cx, &format!("Confirm cancellation-{id}"));
    wait(&v, cx, "cancelled", |s| {
        s.reports.schedules[0].status == ScheduleStatus::Cancelled
    });
    assert!(d.join("lookup").exists());
    assert!(!d.join("review").exists());
}

#[gpui::test]
#[ignore = "uses a separate TLS daemon; run remote.py"]
fn create_schedule_in_chat(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path();
    crate::connection::tests::certificates(d).unwrap();
    fs::write(d.join("token"), TOKEN).unwrap();
    fs::write(
        d.join("daemon.json"),
        json!({"state_directory":"state","bind":"127.0.0.1:0",
        "remote":{"certificate_chain":"leaf.pem","private_key":"server.key","token_file":"token"},
        "chat_titles":false,"defaults":{"model":"test","max_model_turns":8,"token_budget":100}})
        .to_string(),
    )
    .unwrap();
    let mut process = daemon_for(d, "tests::schedule_chat::set_a_schedule_from_chat").unwrap();
    let address = until_file(&d.join("listen"), &mut process).unwrap();
    let (v, cx) = connected_window(d, &address, cx);
    cx.simulate_resize(size(px(1200.), px(850.)));
    wait(&v, cx, "server", |s| matches!(s.status, Status::Connected));
    send_in_new_chat(&v, cx, "Give me a writing prompt every morning at nine.");
    wait(&v, cx, "schedule approval", |s| {
        s.approvals.len() == 1 && s.runs.iter().any(|r| r.status == "waiting")
    });
    let zone = wakefold_chat_ui::schedules::local_zone();
    let approval = cx.update(|_, app| {
        let s = v.read(app);
        let wait = &s.approvals[0].wait;
        let tool = &wait["on"]["ToolApproval"];
        let (title, body, button) = s
            .schedule_approval(tool["tool_name"].as_str().unwrap(), &tool["arguments"])
            .unwrap();
        assert!(title.contains("Morning writing practice"));
        assert!(body.contains(&format!("09:00 {zone}")));
        assert!(body.contains("Daily") && body.contains("No external tools"));
        assert_eq!(button, "Create schedule");
        assert!(s.reports.schedules.is_empty());
        wait["id"].as_str().unwrap().to_owned()
    });
    click(cx, &format!("approve-{approval}"));
    wait(&v, cx, "confirmation", |s| {
        s.runs
            .first()
            .is_some_and(|r| r.outcome.as_deref() == Some("active"))
    });
    click(cx, "show-schedules");
    wait(&v, cx, "chat-created schedule", |s| {
        s.reports.schedules.len() == 1
    });
    let id = cx.update(|_, app| {
        let spec = &v.read(app).reports.schedules[0].spec;
        assert_eq!(spec.calendar.zone, zone);
        assert_eq!(spec.title, "Morning writing practice");
        spec.id
    });
    click(cx, &format!("Pause-{id}"));
    wait(&v, cx, "paused from desktop", |s| {
        s.reports.schedules[0].status == wakefold_chat_ui::schedules::Status::Paused
    });
}
