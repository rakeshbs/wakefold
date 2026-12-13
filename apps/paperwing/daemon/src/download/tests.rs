use std::fs;

use axum::http::Response as HttpResponse;
use futures_util::stream;
use wakefold::{ChatId, WorkspaceStore};

use super::*;

fn workspace(state: &tempfile::TempDir) -> Result<RunWorkspace, DaemonError> {
    let mut store = WorkspaceStore::open(state.path())?;
    Ok(store.open_run_workspace(ChatId::new_v4(), "download")?)
}

#[test]
fn checks_every_redirect_destination() -> Result<(), DaemonError> {
    let base = public_url("https://example.org/assets/source?signature=abc#file")?;
    assert_eq!(
        base.as_str(),
        "https://example.org/assets/source?signature=abc"
    );
    let redirect = |location| {
        HttpResponse::builder()
            .status(StatusCode::FOUND)
            .header(LOCATION, location)
            .body("")
            .map(Response::from)
    };
    assert_eq!(
        redirect_url(&base, &redirect("file.csv")?)?.as_str(),
        "https://example.org/assets/file.csv"
    );
    for invalid in [
        "http://example.org/file",
        "file:///tmp/file",
        "https://user:password@example.org/file",
        "https://localhost./file",
        "https://cdn.home.arpa/file",
        "https://0x7f000001/file",
        "https://169.254.169.254/file",
        "https://100.64.0.1/file",
        "https://[::ffff:127.0.0.1]/file",
        "https://[fc00::1]/file",
        "https://[2002:a00:1::1]/file",
    ] {
        assert!(public_url(invalid).is_err(), "{invalid}");
        assert!(
            redirect_url(&base, &redirect(invalid)?).is_err(),
            "{invalid}"
        );
    }
    Ok(())
}

#[tokio::test]
async fn filters_local_addresses_returned_by_the_resolver() -> Result<(), DaemonError> {
    assert!(PublicDns.resolve("localhost".parse()?).await.is_err());
    Ok(())
}

#[tokio::test]
async fn saves_binary_bytes_under_the_chosen_name_and_refuses_a_collision()
-> Result<(), DaemonError> {
    let state = tempfile::tempdir()?;
    let workspace = workspace(&state)?;
    let path = "inputs/chosen.bin";
    let relative = workspace.agent_relative_directory().join(path);
    let visible = workspace.chat_root().join(&relative);
    let payload = vec![0, 255, 42, 13, 10];
    let (first, stage, output) = Destination::prepare(&workspace, path.into())?;
    let (second, other_stage, other_output) = Destination::prepare(&workspace, path.into())?;
    let bytes = save_body(HttpResponse::new(payload.clone()).into(), output, 5).await?;
    let other_bytes = save_body(HttpResponse::new("other").into(), other_output, 5).await?;
    assert!(!visible.exists());
    assert_eq!(
        first.commit(stage, bytes)?,
        json!({"path": path, "bytes": 5, "publish_path": relative})
    );
    assert!(second.commit(other_stage, other_bytes).is_err());
    assert!(Destination::prepare(&workspace, path.into()).is_err());
    assert_eq!(fs::read(visible)?, payload);
    Ok(())
}

#[tokio::test]
async fn rejects_an_oversize_stream_without_leaving_a_file() -> Result<(), DaemonError> {
    let state = tempfile::tempdir()?;
    let workspace = workspace(&state)?;
    let path = "inputs/oversize.bin";
    let (_, stage, output) = Destination::prepare(&workspace, path.into())?;
    let body =
        reqwest::Body::wrap_stream(stream::iter([Ok::<_, io::Error>("okay"), Ok("too much")]));
    let response = HttpResponse::new(body).into();
    assert_eq!(Response::content_length(&response), None);
    let error = save_body(response, output, 5)
        .await
        .expect_err("stream exceeds the limit");
    assert_eq!(error.to_string(), "Download exceeds the 5-byte limit");
    let staged = workspace
        .chat_root()
        .join(private_workspace::relative(workspace.agent_id()))
        .join(&stage.name);
    drop(stage);
    assert!(!staged.exists());
    assert!(
        !workspace
            .chat_root()
            .join(workspace.agent_relative_directory())
            .join(path)
            .exists()
    );
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn rejects_a_symlink_destination_and_its_parent() -> Result<(), DaemonError> {
    let state = tempfile::tempdir()?;
    let workspace = workspace(&state)?;
    let agent = workspace
        .chat_root()
        .join(workspace.agent_relative_directory());
    let outside = state.path().join("outside");
    fs::create_dir(&outside)?;
    std::os::unix::fs::symlink(&outside, agent.join("linked"))?;
    std::os::unix::fs::symlink(outside.join("missing.bin"), agent.join("linked.bin"))?;
    for path in ["linked/file.bin", "linked.bin", "../outside/file.bin"] {
        assert!(
            Destination::prepare(&workspace, path.into()).is_err(),
            "{path}"
        );
    }
    assert!(outside.read_dir()?.next().is_none());
    Ok(())
}
