use super::*;
use serde_json::json;
use std::{
    fs,
    net::SocketAddr,
    process::{Command, Stdio},
};
use tokio::{net::TcpListener, sync::watch, task::JoinSet};

#[test]
fn historical_activity_tolerates_untyped_tool_fields() {
    // Older dispatch arguments and arbitrary tool results can appear in run summaries.
    let mut snapshot = json!([{
        "run_id":1, "agent_id":1, "run_key":"root", "task":"inspect",
        "latest_event":"tool_call_completed", "status":"runnable",
        "activity":[
            {"sequence":3, "tool":123},
            {"sequence":4, "child_run":1.84467440737096e19},
            {"sequence":5, "tool":"agents.spawn"},
            {"sequence":6, "child_run":42}
        ]
    }]);
    let runs = Vec::<Run>::deserialize(&snapshot).unwrap();
    let activity = &runs[0].activity;
    assert_eq!(activity[0].tool, None);
    assert_eq!(activity[1].child_run, None);
    assert_eq!(activity[2].tool.as_deref(), Some("agents.spawn"));
    assert_eq!(activity[3].child_run, Some(42));

    snapshot[0]["activity"][0]["sequence"] = json!("invalid");
    assert!(Vec::<Run>::deserialize(&snapshot).is_err());
}

#[test]
fn only_new_journal_events_request_fresh_data() {
    let event = |kind: &str, data| Event {
        sequence: 5,
        run_id: 1,
        event: EventBody {
            kind: kind.into(),
            data,
        },
    };
    for change in [
        event("artifact_published", json!({})),
        event("wait_started", json!({"on":"Message"})),
        event("woken", json!({"payload":{"option_id":"b"}})),
        event("tool_call_completed", json!({"value":{"kind":"ui_openui"}})),
        event("tool_call_completed", json!({"value":{"run_id":2}})),
    ] {
        assert!(change.refresh_after(4, None).snapshot);
        assert!(!change.refresh_after(5, None).snapshot);
        assert!(!change.refresh_after(4, None).dashboards);
    }
    let preview = event(
        "tool_call_completed",
        json!({"value":{"kind":"artifact_preview"}}),
    );
    assert!(preview.refresh_after(4, None).dashboards);
    assert!(!preview.refresh_after(4, None).snapshot);
    assert!(!preview.refresh_after(5, None).dashboards);

    let call = json!({
        "id":"doc", "name":"openconnector.execute_action",
        "arguments":{"arguments":{"action":"googledocs.update"}}
    });
    let completion = event("tool_call_completed", json!({"call_id":"doc"}));
    assert!(
        completion
            .refresh_after(4, google_doc_call_id(&call))
            .snapshot
    );
    assert!(!completion.refresh_after(4, Some("other")).snapshot);
}

pub(crate) fn http_fixture(address: SocketAddr) -> Result<Daemon> {
    Ok(Daemon {
        url: Url::parse(&format!("http://{address}/"))?,
        http: Client::builder().no_proxy().build()?,
        auth: None,
        tls: None,
    })
}

/// Record each submitted payload and leave its admission unconfirmed.
pub(crate) fn unconfirmed_runs(
    runtime: &tokio::runtime::Runtime,
) -> (Daemon, std::sync::mpsc::Receiver<Value>) {
    use axum::{Router, http::StatusCode, routing::post};

    let listener = runtime.block_on(TcpListener::bind("127.0.0.1:0")).unwrap();
    let client = http_fixture(listener.local_addr().unwrap()).unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    let router = Router::new().route(
        "/runs",
        post(move |body: String| async move {
            tx.send(serde_json::from_str(&body).unwrap()).unwrap();
            StatusCode::SERVICE_UNAVAILABLE
        }),
    );
    runtime.spawn(async move { axum::serve(listener, router).await.unwrap() });
    (client, rx)
}

#[tokio::test]
async fn chat_search_handles_older_servers_and_rejects_invalid_pages() -> Result<()> {
    use axum::{Json, Router, http::StatusCode, routing::post};
    use wakefold_chat_ui::search::SearchRequest;

    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let client = http_fixture(listener.local_addr()?)?;
    let chat = Uuid::new_v4();
    let router = Router::new().route(
        "/chats/search",
        post(move |Json(q): Json<SearchRequest>| async move {
            let mut hit = json!({"chat_id":chat,"run_id":1,"source":{"kind":"reply"},
            "snippet":"📘","highlight":{"start":0,"end":4}});
            let mut cursor = Value::Null;
            match q.query.as_str() {
                "legacy" => return (StatusCode::METHOD_NOT_ALLOWED, Json(Value::Null)),
                "forbidden" => return (StatusCode::FORBIDDEN, Json(Value::Null)),
                "foreign" => hit["chat_id"] = json!(Uuid::new_v4()),
                "utf8" => hit["highlight"]["end"] = json!(2),
                "stuck" => cursor = json!({"chat_id":chat,"before_run":q.before_run}),
                _ => {}
            }
            (
                StatusCode::OK,
                Json(json!({"matches":[hit],"resume":cursor})),
            )
        }),
    );
    let task = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let search = |query: &str| {
        client.search_chats(SearchRequest {
            query: query.into(),
            chats: vec![chat],
            before_run: Some(5),
        })
    };
    assert!(search("legacy").await?.is_none());
    for query in ["foreign", "forbidden", "utf8", "stuck"] {
        assert!(search(query).await.is_err(), "{query}");
    }
    assert_eq!(search("📘").await?.unwrap().matches[0].snippet, "📘");
    task.abort();
    Ok(())
}

#[tokio::test]
async fn dashboard_refresh_reports_recovery_and_propagates_watcher_errors() -> Result<()> {
    use axum::{Router, http::StatusCode, routing::get};

    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let client = http_fixture(listener.local_addr()?)?;
    let (status, reply) = watch::channel(StatusCode::INTERNAL_SERVER_ERROR);
    let router = Router::new().route(
        "/chats/{chat}/dashboards",
        get(move || async move { (*reply.borrow(), "[]") }),
    );
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let chat = Some(Uuid::new_v4());
    let (tx, mut rx) = mpsc::channel(4);
    let mut known = Some(Ok(vec![]));
    client.refresh_dashboards(chat, &mut known, &tx).await?;
    assert!(matches!(
        rx.try_recv()?,
        Update::DashboardDrafts { drafts: Err(_), .. }
    ));

    status.send(StatusCode::OK)?;
    client.refresh_dashboards(chat, &mut known, &tx).await?;
    assert!(
        matches!(rx.try_recv()?, Update::DashboardDrafts { drafts: Ok(drafts), .. } if drafts.is_empty())
    );
    client.refresh_dashboards(chat, &mut known, &tx).await?;
    assert!(rx.try_recv().is_err());

    for code in [
        StatusCode::UNAUTHORIZED,
        StatusCode::FORBIDDEN,
        StatusCode::GONE,
    ] {
        status.send(code)?;
        let error = client
            .refresh_dashboards(chat, &mut known, &tx)
            .await
            .unwrap_err();
        assert_eq!(
            error.downcast_ref::<reqwest::Error>().unwrap().status(),
            Some(code)
        );
    }
    drop(rx);
    status.send(StatusCode::INTERNAL_SERVER_ERROR)?;
    assert!(
        client
            .refresh_dashboards(chat, &mut known, &tx)
            .await
            .is_err()
    );
    Ok(())
}

#[tokio::test]
async fn live_replies_continue_while_dashboard_refreshes_coalesce() -> Result<()> {
    use axum::{Router, extract::ws, routing::get};
    use tokio::sync::oneshot;

    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let client = http_fixture(listener.local_addr()?)?;
    let (requests, mut pending) = mpsc::unbounded_channel();
    let (sockets, mut connected) = mpsc::channel(1);
    let router = Router::new()
        .route(
            "/chats/{chat}/runs",
            get(|| async {
                json!([{"run_id":1,"agent_id":1,"run_key":"one","task":"test",
                "latest_event":"run_started","status":"runnable"}])
                .to_string()
            }),
        )
        .route(
            "/chats/{chat}/dashboards",
            get(move || async move {
                let (reply, response) = oneshot::channel::<&'static str>();
                requests.send(reply).unwrap();
                response.await.unwrap_or("[]")
            }),
        )
        .route(
            "/runs/1/events",
            get(move |upgrade: ws::WebSocketUpgrade| async move {
                upgrade.on_upgrade(move |socket| async move { sockets.send(socket).await.unwrap() })
            }),
        )
        .fallback(|| async { "[]" });
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let (tx, mut rx) = mpsc::channel(16);
    let watcher =
        tokio::spawn(async move { client.watch(Some(Uuid::new_v4()), Some(1), tx).await });
    time::timeout(Duration::from_secs(4), async {
        // Keep the initial list request open until all four socket frames arrive.
        let first = pending.recv().await.unwrap();
        let mut socket = connected.recv().await.unwrap();
        for sequence in 1..=3 {
            let event = json!({
                "run_id": 1, "sequence": sequence,
                "event": {"kind":"tool_call_completed","data":{"value":{"kind":"artifact_preview"}}}
            });
            socket
                .send(ws::Message::Text(event.to_string().into()))
                .await
                .unwrap();
        }
        let reply = json!({
            "run_id": 1,
            "live_reply": {"request_sequence":4,"text":"Still streaming","commentary":""}
        });
        socket
            .send(ws::Message::Text(reply.to_string().into()))
            .await
            .unwrap();
        let mut events = 0;
        loop {
            match rx.recv().await.unwrap() {
                Update::Event(_) => events += 1,
                Update::LiveReply(reply) => {
                    assert_eq!(reply.live_reply.unwrap().text, "Still streaming");
                    break;
                }
                Update::Models(_) | Update::Snapshot { .. } => {}
                _ => panic!("unexpected update before dashboard response"),
            }
        }
        assert_eq!(events, 3);
        assert!(pending.try_recv().is_err());
        first.send("[]").unwrap();
        assert!(matches!(
            rx.recv().await,
            Some(Update::DashboardDrafts { drafts: Ok(d), .. }) if d.is_empty()
        ));
        let next = pending.recv().await.unwrap();
        let updated =
            r#"[{"agent_id":1,"dashboard_id":"one","title":"Updated","view_revision":"2"}]"#;
        next.send(updated).unwrap();
        assert!(matches!(
            rx.recv().await,
            Some(Update::DashboardDrafts { drafts: Ok(d), .. }) if d.len() == 1
        ));
        assert!(pending.try_recv().is_err());
        drop(rx);
        watcher.await.unwrap();
    })
    .await?;
    Ok(())
}

pub(crate) fn certificates(dir: &Path) -> Result<()> {
    fn openssl(dir: &Path, args: &[&str]) -> Result<()> {
        let output = Command::new("openssl")
            .args(args)
            .current_dir(dir)
            .output()?;
        ensure!(
            output.status.success(),
            "openssl failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        Ok(())
    }
    fs::write(
        dir.join("ca.cnf"),
        "[req]\ndistinguished_name=dn\nprompt=no\nx509_extensions=ca\n[dn]\nCN=Wakefold Test CA\n[ca]\nbasicConstraints=critical,CA:TRUE\nkeyUsage=critical,keyCertSign,cRLSign\nsubjectKeyIdentifier=hash\n",
    )?;
    fs::write(
        dir.join("leaf.cnf"),
        "basicConstraints=critical,CA:FALSE\nkeyUsage=critical,digitalSignature,keyEncipherment\nextendedKeyUsage=serverAuth\nsubjectAltName=DNS:localhost\n",
    )?;
    openssl(
        dir,
        &[
            "req", "-x509", "-newkey", "rsa:2048", "-nodes", "-days", "1", "-config", "ca.cnf",
            "-keyout", "ca.key", "-out", "ca.pem",
        ],
    )?;
    openssl(
        dir,
        &[
            "req",
            "-new",
            "-newkey",
            "rsa:2048",
            "-nodes",
            "-subj",
            "/CN=localhost",
            "-keyout",
            "server.key",
            "-out",
            "leaf.csr",
        ],
    )?;
    openssl(
        dir,
        &[
            "x509",
            "-req",
            "-in",
            "leaf.csr",
            "-CA",
            "ca.pem",
            "-CAkey",
            "ca.key",
            "-CAcreateserial",
            "-days",
            "1",
            "-extfile",
            "leaf.cnf",
            "-out",
            "leaf.pem",
        ],
    )
}

// This forwards encrypted bytes. Pausing it drops existing connections while the daemon keeps running.
async fn network_link(upstream: SocketAddr) -> Result<(SocketAddr, watch::Sender<bool>)> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let address = listener.local_addr()?;
    let (control, mut enabled) = watch::channel(true);
    tokio::spawn(async move {
        let mut links = JoinSet::new();
        loop {
            tokio::select! {
                changed=enabled.changed()=>{
                    if changed.is_err(){break;}
                    if !*enabled.borrow(){links.shutdown().await;}
                }
                Some(_)=links.join_next(),if !links.is_empty()=>{}
                Ok((mut socket,_))=listener.accept()=>{
                    if *enabled.borrow(){links.spawn(async move{
                        if let Ok(mut daemon)=TcpStream::connect(upstream).await{let _=tokio::io::copy_bidirectional(&mut socket,&mut daemon).await;}
                    });}
                }
            }
        }
    });
    Ok((address, control))
}
async fn post(d: &Daemon, path: &str, body: Value) -> Result<reqwest::Response> {
    Ok(d.http
        .post(d.url.join(path)?)
        .header(AUTHORIZATION, d.auth.as_ref().unwrap())
        .json(&body)
        .send()
        .await?
        .error_for_status()?)
}

#[tokio::test]
#[ignore = "launches a daemon process and opens TLS sockets; run apps/paperwing/ui/tests/remote.py"]
async fn reconnect_to_remote_daemon() -> Result<()> {
    time::timeout(Duration::from_secs(55), scenario()).await?
}

async fn scenario() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let base = dir.path();
    certificates(base)?;
    let token = "temporary-test-credential-for-this-process";
    fs::write(base.join("token"), token)?;
    let config = base.join("daemon.json");
    fs::write(
        &config,
        serde_json::to_vec(&json!({
            "state_directory":"state","bind":"127.0.0.1:0",
            "remote":{"certificate_chain":"leaf.pem","private_key":"server.key","token_file":"token"},
            "skills":{"notices":{"description":"Wait for a notice","tools":[{"kind":"timer_wait"},{"kind":"wait_for_message"}]}},
            "chat_titles":false,"defaults":{"model":"scripted-workflow-provider","max_model_turns":6,"token_budget":30,"tool_grants":{"notices.wait":"require_approval"}}
        }))?,
    )?;
    let executable = std::env::var_os("WAKEFOLD_TEST_DAEMON")
        .context("Run apps/paperwing/ui/tests/remote.py")?;
    let mut process = tokio::process::Command::new(executable)
        .kill_on_drop(true)
        .args([
            "--exact",
            "tests::http_messages_survive_daemon_restart",
            "--nocapture",
        ])
        .env("WAKEFOLD_DAEMON_TEST_CONFIG", &config)
        .stdout(Stdio::null())
        .spawn()?;
    let address = loop {
        ensure!(
            process.try_wait()?.is_none(),
            "Daemon exited during startup."
        );
        if let Some(a) = fs::read_to_string(base.join("listen"))
            .ok()
            .and_then(|s| s.parse::<SocketAddr>().ok())
        {
            break a;
        }
        time::sleep(Duration::from_millis(20)).await;
    };
    let ca = base.join("ca.pem");
    let profile = Profile::remote(
        "Test daemon",
        &format!("https://localhost:{}", address.port()),
    )?;
    let daemon = Daemon::new(&profile, Some(token), Some(&ca))?;
    let empty = post(&daemon, "chats", json!({}))
        .await?
        .json::<Value>()
        .await?;
    assert_eq!(
        daemon.chats().await?[0].chat_id.to_string(),
        empty["chat_id"].as_str().unwrap()
    );
    let chat = Uuid::from_u128(42);
    let root=post(&daemon,"runs",json!({"chat_id":chat,"run_key":"remote-check","prompt":"After approval, receive two client messages."})).await?.json::<Value>().await?;
    let run = root["run_id"].as_i64().unwrap();
    for supplied in [None, Some("wrong")] {
        let mut invalid = daemon.clone();
        invalid.auth = supplied.map(|s| HeaderValue::from_str(&format!("Bearer {s}")).unwrap());
        assert!(rejected(&invalid.chats().await.unwrap_err()));
        assert!(rejected(&invalid.socket(run, 0).await.unwrap_err()));
    }
    let untrusted = Daemon::new(&profile, Some(token), None)?;
    assert!(untrusted.chats().await.is_err() && untrusted.socket(run, 0).await.is_err());
    let wrong_host = Profile::remote(
        "Wrong name",
        &format!("https://127.0.0.1:{}", address.port()),
    )?;
    let mismatch = Daemon::new(&wrong_host, Some(token), Some(&ca))?;
    assert!(mismatch.chats().await.is_err() && mismatch.socket(run, 0).await.is_err());
    let (link, online) = network_link(address).await?;
    let via = Profile::remote(
        "Via test link",
        &format!("https://localhost:{}", link.port()),
    )?;
    let watched = Daemon::new(&via, Some(token), Some(&ca))?;
    let (tx, mut rx) = mpsc::channel(64);
    let watcher = tokio::spawn(async move { watched.watch(Some(chat), Some(run), tx).await });
    let mut seen = Vec::new();
    let wait = loop {
        match rx.recv().await.context("watcher stopped")? {
            Update::Event(e) => {
                let id = (e.event.kind == "wait_started")
                    .then(|| e.event.data["id"].as_str().unwrap().to_owned());
                seen.push(e);
                if let Some(id) = id {
                    break id;
                }
            }
            Update::Attention(e) | Update::Reconnecting(e) => bail!("{e}"),
            _ => {}
        }
    };
    online.send(false)?;
    while !matches!(
        rx.recv().await.context("watcher stopped")?,
        Update::Reconnecting(_)
    ) {}
    let before = seen.last().unwrap().sequence;
    let pending: Vec<Approval> = daemon.get("approvals").await?;
    assert_eq!(pending[0].wait["id"], wait);
    post(
        &daemon,
        &format!("approvals/{wait}"),
        json!({"approved":true}),
    )
    .await?;
    for (key, state) in [
        ("notice-1", "queued before waiting"),
        ("notice-2", "arrived while waiting"),
    ] {
        post(
            &daemon,
            &format!("runs/{run}/messages"),
            json!({"message_key":key,"payload":{"status":state}}),
        )
        .await?;
    }
    let history = loop {
        let events: Vec<Event> = daemon.get(&format!("chats/{chat}/history")).await?;
        if events
            .last()
            .is_some_and(|e| e.event.kind == "run_finished")
        {
            break events;
        }
        if events.last().is_some_and(|e| e.event.kind == "run_failed") {
            bail!("Fixture run failed");
        }
        time::sleep(Duration::from_millis(30)).await;
    };
    online.send(true)?;
    let mut refreshed = false;
    loop {
        match rx.recv().await.context("watcher stopped")? {
            Update::Snapshot {
                runs, approvals, ..
            } => {
                refreshed = runs
                    .iter()
                    .any(|r| r.run_id == run && r.status == "completed")
                    && approvals.is_empty();
            }
            Update::Event(e) => {
                assert!(
                    refreshed,
                    "run tree and approvals must refresh before replay"
                );
                let done = e.event.kind == "run_finished";
                seen.push(e);
                if done {
                    break;
                }
            }
            Update::Attention(e) => bail!("{e}"),
            _ => {}
        }
    }
    assert_eq!(seen, history);
    assert_eq!(seen.last().unwrap().event.data, "Received both messages");
    println!(
        "HTTPS/WSS passed authentication and certificate checks. Dropped after sequence {before}; recovered all {} events and exactly one final result.",
        seen.len()
    );
    watcher.abort();
    process.kill().await?;
    Ok(())
}

#[tokio::test]
async fn identify_a_legacy_daemon_on_an_occupied_local_port() -> Result<()> {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    for (chat_response, compatible) in [("[]", true), ("{}", false)] {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let mut daemon = Daemon::new(&Profile::local(), None, None)?;
        daemon
            .url
            .set_port(Some(listener.local_addr()?.port()))
            .unwrap();
        let responder = tokio::spawn(async move {
            for (path, body) in [("/health", r#"{"status":"ok"}"#), ("/chats", chat_response)] {
                let (socket, _) = listener.accept().await?;
                let mut stream = BufReader::new(socket);
                let mut line = String::new();
                stream.read_line(&mut line).await?;
                assert_eq!(line.trim(), format!("GET {path} HTTP/1.1"));
                loop {
                    line.clear();
                    if stream.read_line(&mut line).await? == 0 || line == "\r\n" {
                        break;
                    }
                }
                let response = format!(
                    "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",
                    body.len()
                );
                stream.get_mut().write_all(response.as_bytes()).await?;
            }
            Ok::<_, std::io::Error>(())
        });
        let ready = daemon.local_daemon_ready().await;
        if compatible {
            assert!(ready?);
        } else {
            assert!(ready.is_err());
        }
        responder.await??;
    }
    Ok(())
}
