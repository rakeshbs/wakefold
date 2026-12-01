use std::fs;
use std::net::{Ipv4Addr, SocketAddrV4, TcpListener};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use serde_json::json;
use tokio::process::{Child, Command};
use tokio::time::{sleep, timeout};

const FIXTURE: &str = r#"
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::PathBuf;

fn main() {
    assert!(std::env::var_os("OPENAI_API_KEY").is_none());
    assert!(std::env::var_os("PAPERWING_OPENCONNECTOR_TOKEN").is_none());
    assert_eq!(std::env::var("OOMOL_CONNECT_ADMIN_TOKEN").unwrap(), "fixture-admin");
    let directory = PathBuf::from(std::env::var_os("OOMOL_CONNECT_DATA_DIR").unwrap());
    let host = std::env::var("HOST").unwrap();
    let port = std::env::var("PORT").unwrap();
    let listener = TcpListener::bind(format!("{host}:{port}")).unwrap();
    let mut state = std::fs::OpenOptions::new().create(true).append(true).open(directory.join("starts")).unwrap();
    writeln!(state, "started").unwrap();
    for incoming in listener.incoming() {
        let mut stream = incoming.unwrap();
        let mut buf = [0u8; 1024];
        if stream.read(&mut buf).unwrap() > 0 {
            stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 11\r\nConnection: close\r\n\r\n{\"ok\":true}").unwrap();
        }
    }
}
"#;

fn compile_fixture(directory: &Path) -> PathBuf {
    let source = directory.join("fixture.rs");
    let executable = directory.join(format!("openconnector{}", std::env::consts::EXE_SUFFIX));
    fs::write(&source, FIXTURE).unwrap();
    let output = std::process::Command::new("rustc")
        .arg(source)
        .arg("-o")
        .arg(&executable)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    executable
}

fn start_daemon(config: &Path) -> Child {
    Command::new(env!("CARGO_BIN_EXE_wakefold"))
        .arg("serve")
        .arg(config)
        .env_remove("WAKEFOLD_DESKTOP_SANDBOX")
        .env("OPENAI_API_KEY", "fixture-unused")
        .env("PAPERWING_OPENCONNECTOR_TOKEN", "fixture-mcp")
        .env("OOMOL_CONNECT_ADMIN_TOKEN", "fixture-admin")
        .env("OOMOL_CONNECT_ENCRYPTION_KEY", "fixture-key")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .unwrap()
}

async fn wait_ready(address: SocketAddrV4, child: &mut Child) {
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    timeout(Duration::from_secs(12), async {
        loop {
            assert!(
                child.try_wait().unwrap().is_none(),
                "daemon exited during startup"
            );
            if client
                .get(format!("http://{address}/health"))
                .send()
                .await
                .is_ok_and(|response| response.status().is_success())
            {
                break;
            }
            sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("daemon must become ready");
}

async fn wait_for_companion_exit(address: SocketAddrV4) {
    timeout(Duration::from_secs(10), async {
        while tokio::net::TcpStream::connect(address).await.is_ok() {
            sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("the native companion must close its listening socket");
}

#[tokio::test]
async fn native_companion_follows_daemon_and_persists_its_data() {
    let directory = tempfile::tempdir().unwrap();
    let executable = compile_fixture(directory.path());
    let config = directory.path().join("daemon.json");
    let daemon_port = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let companion_port = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let daemon = SocketAddrV4::new(
        Ipv4Addr::LOCALHOST,
        daemon_port.local_addr().unwrap().port(),
    );
    let companion = SocketAddrV4::new(
        Ipv4Addr::LOCALHOST,
        companion_port.local_addr().unwrap().port(),
    );
    fs::write(
        &config,
        json!({
            "state_directory": "state", "bind": daemon.to_string(), "chat_titles": false,
            "defaults": {"model": "fixture", "max_model_turns": 3, "token_budget": 100},
            "openconnector": {"executable": executable, "port": companion.port()},
        })
        .to_string(),
    )
    .unwrap();
    drop((daemon_port, companion_port));

    let mut child = start_daemon(&config);
    wait_ready(daemon, &mut child).await;
    child.kill().await.unwrap();
    wait_for_companion_exit(companion).await;

    let mut child = start_daemon(&config);
    wait_ready(daemon, &mut child).await;
    assert_eq!(
        fs::read_to_string(directory.path().join("state/openconnector/starts")).unwrap(),
        "started\nstarted\n"
    );
    #[cfg(unix)]
    {
        let pid = libc::pid_t::try_from(child.id().unwrap()).unwrap();
        // SAFETY: the PID belongs to the running daemon started by this test.
        assert_eq!(unsafe { libc::kill(pid, libc::SIGTERM) }, 0);
        assert!(
            timeout(Duration::from_secs(10), child.wait())
                .await
                .unwrap()
                .unwrap()
                .success()
        );
    }
    #[cfg(not(unix))]
    child.kill().await.unwrap();
    wait_for_companion_exit(companion).await;
}
