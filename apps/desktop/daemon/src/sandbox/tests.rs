use std::fs;
use std::path::PathBuf;
use std::time::Duration;

use serde_json::{Value, json};
use wakefold::{ChatId, WorkspaceStore};

use super::{Config, Sandbox};

const PROBE: &str = r#"
import json, os, pathlib, socket, sys
args = json.load(sys.stdin)
agents = pathlib.Path("/workspace/agents")
peer = agents / str(args["peer"]) / "shared.txt"
hidden = agents / str(args["hidden"]) / "private.txt"
other = agents / str(args["other"]) / "private.txt"
pathlib.Path(args["output"]).write_text("written by sandbox")
try:
    peer.write_text("changed")
    can_write = True
except OSError:
    can_write = False
try:
    peer.unlink()
    can_unlink = True
except OSError:
    can_unlink = False
try:
    (agents / "unexpected").mkdir()
    can_create_peer = True
except OSError:
    can_create_peer = False
print(json.dumps({
    "uid": os.getuid(),
    "cwd": os.getcwd(),
    "peer": peer.read_text(),
    "can_write": can_write,
    "can_unlink": can_unlink,
    "can_create_peer": can_create_peer,
    "hidden": hidden.exists(),
    "other": other.exists(),
    "host_database": pathlib.Path(args["database"]).exists(),
    "host_credentials": "OPENAI_API_KEY" in os.environ,
    "interfaces": [name for _, name in socket.if_nameindex()],
}))
"#;

fn python(source: &str) -> Vec<String> {
    ["/usr/bin/python3", "-I", "-c", source]
        .map(str::to_owned)
        .into()
}

fn test_backend() -> Value {
    if cfg!(target_os = "macos") {
        json!({
            "kind": "apple_container",
            "image": std::env::var("WAKEFOLD_SANDBOX_TEST_IMAGE").expect("supply an Apple container test image"),
            "executable": std::env::var_os("WAKEFOLD_SANDBOX_TEST_CONTAINER").map_or_else(|| PathBuf::from("container"), PathBuf::from),
        })
    } else {
        json!({"kind": "bubblewrap"})
    }
}

#[tokio::test]
#[ignore = "requires the sandbox image with the offline web app starter"]
async fn workspace_command_builds_a_svelte_app_with_default_limits() {
    let state = tempfile::tempdir().unwrap();
    let mut store = WorkspaceStore::open(state.path()).unwrap();
    let workspace = store
        .open_run_workspace(ChatId::new_v4(), "author")
        .unwrap();
    let config = serde_json::from_value(json!({
        "backend":test_backend(), "memory_mib":256
    }))
    .unwrap();
    let sandbox = Sandbox::new(config, state.path()).await.unwrap();
    let result = super::command::execute(&sandbox, &workspace, &json!({
        "argv":["sh", "-ec", concat!(
            "mkdir tracker && cp -R /usr/local/share/wakefold/web-app/starter/. tracker/ ",
            "&& ln -s /usr/local/share/wakefold/web-app/node_modules tracker/node_modules ",
            "&& cd tracker && node --v8-pool-size=2 ./node_modules/vite/bin/vite.js build --configLoader runner ",
            "&& test -s dist/index.html"
        )]
    })).await;
    let stop = wakefold::CancellationToken::new();
    stop.cancel();
    sandbox.maintain(&stop).await;
    let result = result.unwrap();
    assert_eq!(result["exit_code"], 0, "{result}");
    assert_eq!(result["timed_out"], false);
}

#[tokio::test]
#[ignore = "requires a real sandbox with the PDF authoring toolchain"]
async fn workspace_command_builds_pdfs_with_the_bundled_tools() {
    let state = tempfile::tempdir().unwrap();
    let mut store = WorkspaceStore::open(state.path()).unwrap();
    let caller = store
        .open_run_workspace(ChatId::new_v4(), "author")
        .unwrap();
    let config =
        serde_json::from_value(json!({"backend":test_backend(),"memory_mib":256})).unwrap();
    let sandbox = Sandbox::new(config, state.path()).await.unwrap();
    let script = r#"
from pathlib import Path
import json, re, shutil, subprocess, sys
from pypdf import PdfReader

starter = Path("/wakefold/skills")
shutil.copyfile(starter / "pdf/report.py", "report.py")
subprocess.run([sys.executable, "report.py"], check=True)
Path("sample.typ").write_text("= Branch visits")
subprocess.run(["typst", "compile", "sample.typ", "sample.pdf"], check=True)
for path, title in [("report.pdf", "Report"), ("sample.pdf", "Branch visits")]:
    pages = PdfReader(path).pages
    assert len(pages) == 1 and title in pages[0].extract_text(), path

html = (starter / "dashboard/dashboard.html").read_text()
state = json.loads(re.search(r'<script[^>]+id="wakefold-state"[^>]*>(.*?)</script>', html, re.S)[1])
assert state["view"]["fields"] == {"category": "text", "value": "number"}
"#;
    let result = super::command::execute(&sandbox, &caller, &json!({"argv":python(script)})).await;
    let stop = wakefold::CancellationToken::new();
    stop.cancel();
    sandbox.maintain(&stop).await;
    let result = result.unwrap();
    assert_eq!(result["exit_code"], 0, "{result}");
}

#[tokio::test]
#[ignore = "requires a real Apple container service or Linux Bubblewrap and systemd user session"]
async fn workspace_permissions_and_limits_survive_reuse() {
    let state = tempfile::tempdir().unwrap();
    let mut store = WorkspaceStore::open(state.path()).unwrap();
    let chat_id = ChatId::new_v4();
    let caller = store.open_run_workspace(chat_id, "caller").unwrap();
    let peer = store.open_run_workspace(chat_id, "shared").unwrap();
    let hidden = store.open_run_workspace(chat_id, "unshared").unwrap();
    let restricted = store.open_run_workspace(chat_id, "restricted").unwrap();
    let other = store
        .open_run_workspace(ChatId::new_v4(), "outside")
        .unwrap();
    for (workspace, name) in [
        (&peer, "shared.txt"),
        (&hidden, "private.txt"),
        (&other, "private.txt"),
    ] {
        fs::write(
            workspace
                .chat_root()
                .join(workspace.agent_relative_directory())
                .join(name),
            "original",
        )
        .unwrap();
    }
    let config: Config = serde_json::from_value(json!({
        "backend": test_backend(), "memory_mib": 96, "call_timeout_seconds": 2,
        "idle_seconds": 1,
        "read_peers": {restricted.agent_id().get().to_string(): [peer.agent_id()]},
    }))
    .unwrap();
    let sandbox = Sandbox::new(config, state.path()).await.unwrap();
    let probe_input = |output: &str, peer_id| {
        json!({
            "peer": peer_id,
            "hidden": hidden.agent_id(),
            "other": other.agent_id(),
            "database": state.path().join("wakefold.sqlite3"),
            "output": output,
        })
    };
    let report = sandbox
        .run(
            &caller,
            &python(PROBE),
            &probe_input("first.csv", peer.agent_id()),
        )
        .await
        .unwrap();
    assert_eq!(
        report["cwd"],
        format!("/workspace/agents/{}", caller.agent_id())
    );
    assert!(report["uid"].as_u64().unwrap() > 0);
    assert_eq!(report["peer"], "original");
    assert_eq!(
        report["hidden"], true,
        "a peer needs no explicit read grant"
    );
    for key in [
        "can_write",
        "can_unlink",
        "can_create_peer",
        "other",
        "host_database",
        "host_credentials",
    ] {
        assert_eq!(report[key], false, "{key}: {report}");
    }
    assert_eq!(report["interfaces"], json!(["lo"]));
    // Exercise the built-in workspace tool on the same backend used by configured JSON tools.
    let terminal = |args| {
        let sandbox = &sandbox;
        let caller = &caller;
        async move {
            super::command::execute(sandbox, caller, &args)
                .await
                .unwrap()
        }
    };
    let result =
        terminal(json!({"argv":["sh","-c","printf 'ok'; printf 'note' >&2; exit 7"]})).await;
    assert_eq!(result["exit_code"], 7);
    assert_eq!(result["stdout"], "ok");
    assert_eq!(result["stderr"], "note");
    assert_eq!(result["timed_out"], false);
    let result = terminal(json!({"argv":["pwd"],"cwd":".."})).await;
    assert_eq!(result["stdout"], "/workspace/agents\n");
    let result = terminal(json!({"argv":["python3","-c","print('a'*65536)"]})).await;
    assert_eq!(result["stdout"].as_str().unwrap().len(), 32 * 1024);
    assert_eq!(result["truncated"]["stdout"], true);
    let result = terminal(json!({"argv":["sleep","5"]})).await;
    assert_eq!(result["timed_out"], true);
    assert_ne!(result["exit_code"], 0);
    let result = terminal(json!({"argv":["wakefold-nonexistent-command"]})).await;
    assert_eq!(result["exit_code"], 127);
    let agent = crate::files::open_agent(&caller).unwrap();
    let private = crate::private_workspace::open(&caller).unwrap();
    agent.write("dashboard.html", "<h1>Output</h1>").unwrap();
    agent.write("input.json", "[]").unwrap();
    let definition = serde_json::from_value(
        json!({"title":"Shell preview","path":"dashboard.html","input_path":"input.json"}),
    )
    .unwrap();
    let preview = crate::preview::register(&agent, &private, definition).unwrap();
    let result = terminal(json!({"argv":["sh","-c","printf '[42]' > input.json"]})).await;
    assert_eq!(result["kind"], "artifact_preview");
    assert_eq!(result["exit_code"], 0);
    let id = preview["preview_id"].as_str().unwrap();
    assert_eq!(
        crate::preview::load(&private, id).unwrap().unwrap()["input_text"],
        "[42]"
    );
    let result = terminal(json!({"argv":["ls","-a"]})).await;
    assert!(result.get("kind").is_none());
    assert!(!result["stdout"].as_str().unwrap().contains(".wakefold-"));
    let result = terminal(json!({"argv":["sh","-c","printf '{' > input.json"]})).await;
    assert!(result["preview_warning"].is_string());
    assert_eq!(
        crate::preview::load(&private, id).unwrap().unwrap()["input_text"],
        "[42]"
    );

    let slot = sandbox.agents.lock().await[&caller.agent_id()].clone();
    let first_pid = slot.lock().await.as_ref().unwrap().child.id();
    let newcomer = store.open_run_workspace(chat_id, "newcomer").unwrap();
    fs::write(
        newcomer
            .chat_root()
            .join(newcomer.agent_relative_directory())
            .join("shared.txt"),
        "new peer",
    )
    .unwrap();
    let second = sandbox
        .run(
            &caller,
            &python(PROBE),
            &probe_input("second.csv", newcomer.agent_id()),
        )
        .await
        .unwrap();
    let mut expected = report.clone();
    expected["peer"] = json!("new peer");
    assert_eq!(second, expected);
    assert_eq!(slot.lock().await.as_ref().unwrap().child.id(), first_pid);
    let restricted_report = sandbox
        .run(
            &restricted,
            &python(PROBE),
            &probe_input("restricted.csv", peer.agent_id()),
        )
        .await
        .unwrap();
    assert_eq!(restricted_report["peer"], "original");
    assert_eq!(
        restricted_report["hidden"], false,
        "an explicit allowlist limits peer access"
    );
    assert_eq!(restricted_report["can_write"], false);
    assert_ne!(
        restricted_report["uid"], report["uid"],
        "agent processes need separate identities"
    );
    if cfg!(target_os = "macos") {
        assert_eq!(
            sandbox.chats.lock().await.len(),
            1,
            "one VM per conversation"
        );
    }

    let working = caller.chat_root().join(caller.agent_relative_directory());
    for name in ["first.csv", "second.csv"] {
        assert_eq!(
            fs::read_to_string(working.join(name)).unwrap(),
            "written by sandbox"
        );
    }

    let timeout_script = r#"
import subprocess, sys, time
subprocess.Popen([sys.executable, "-I", "-c",
    'import time,pathlib; time.sleep(2.5); pathlib.Path("escaped-timeout").touch()'])
time.sleep(30)
"#;
    let timeout = sandbox
        .run(&caller, &python(timeout_script), &Value::Null)
        .await
        .unwrap_err();
    assert!(timeout.to_string().contains("timed out"), "{timeout}");
    tokio::time::sleep(Duration::from_millis(650)).await;
    assert!(!working.join("escaped-timeout").exists());

    let cancel_script = r#"
import pathlib, subprocess, sys, time
subprocess.Popen([sys.executable, "-I", "-c",
    'import time,pathlib; time.sleep(1); pathlib.Path("escaped-cancel").touch()'])
pathlib.Path("cancel-started").touch()
time.sleep(30)
"#;
    {
        let argv = python(cancel_script);
        let invocation = sandbox.run(&caller, &argv, &Value::Null);
        tokio::pin!(invocation);
        let started = async {
            while !working.join("cancel-started").exists() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        };
        tokio::select! {
            result = &mut invocation => panic!("tool ended before test could cancel it: {result:?}"),
            ready = tokio::time::timeout(Duration::from_secs(8), started) => {
                ready.expect("test must cancel a running tool");
            }
        }
    }
    tokio::time::sleep(Duration::from_millis(1150)).await;
    assert!(!working.join("escaped-cancel").exists());

    // A cgroup OOM can terminate its sandbox supervisor along with the tool.
    // Exercise it in a separate agent so it cannot mask timeout assertions.
    sandbox
        .run(&hidden, &python("print('true')"), &Value::Null)
        .await
        .unwrap();
    let memory = sandbox
        .run(
            &hidden,
            &python(
                "x = bytearray(192 * 1024 * 1024); x[::4096] = b'x' * (192 * 256); print('true')",
            ),
            &Value::Null,
        )
        .await;
    assert!(memory.is_err(), "the command must hit the agent memory cap");

    // Release the test's reference so the idle sweep can retire the session.
    drop(slot);
    let stop = wakefold::CancellationToken::new();
    let wait_for_idle = async {
        let idle = tokio::time::timeout(Duration::from_secs(12), async {
            loop {
                if sandbox.agents.lock().await.is_empty() && sandbox.chats.lock().await.is_empty() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(30)).await;
            }
        })
        .await;
        stop.cancel();
        idle.expect("idle sessions and their chat VM must be retired");
    };
    tokio::join!(sandbox.maintain(&stop), wait_for_idle);
    assert!(
        working.join("first.csv").exists(),
        "workspace survives sandbox cleanup"
    );
}
