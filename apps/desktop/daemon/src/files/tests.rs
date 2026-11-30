use super::*;

const WRITE: &str = "wakefold-00000000000000000000000000000001";
const EDIT: &str = "wakefold-00000000000000000000000000000002";
const DELETE: &str = "wakefold-00000000000000000000000000000003";
const OTHER: &str = "wakefold-00000000000000000000000000000004";

#[test]
fn edits_are_versioned_and_a_replay_cannot_overwrite_later_work() -> Result<(), DaemonError> {
    let temp = tempfile::tempdir()?;
    let chat = wakefold::ChatId::new_v4();
    let mut store = wakefold::WorkspaceStore::open(temp.path())?;
    let workspace = store.open_run_workspace(chat, "author")?;
    let other = store.open_run_workspace(chat, "reader")?;
    let path = "report/index.html";
    let run = |tool: FileTool, key, args| tool.run(&workspace, key, args);
    let write = json!({"path":path, "content":"<p>Old value</p>\n<footer>Keep</footer>\n"});
    let created = run(FileTool::Write, Some(WRITE), write.clone())?;
    assert_eq!(
        created["publish_path"],
        workspace
            .agent_relative_directory()
            .join(path)
            .to_str()
            .unwrap()
    );
    assert!(run(FileTool::Write, Some(OTHER), write.clone()).is_err());
    let read = run(
        FileTool::Read,
        None,
        json!({"path":path,"start_line":2,"end_line":2}),
    )?;
    assert_eq!(read["version"], created["version"]);
    assert_eq!(read["content"], "<footer>Keep</footer>\n");
    assert!(
        FileTool::Read
            .run(&other, None, json!({"path":path}))
            .is_err()
    );

    let edit = json!({
        "path":path, "base_version":read["version"],
        "diff":"--- report/index.html\n+++ report/index.html\n@@ -1 +1 @@\n-<p>Old value</p>\n+<p>New value</p>\n"
    });
    let edited = run(FileTool::Edit, Some(EDIT), edit.clone())?;
    assert_eq!(run(FileTool::Edit, Some(EDIT), edit.clone())?, edited);
    assert_eq!(run(FileTool::Write, Some(WRITE), write.clone())?, created);
    assert!(run(FileTool::Edit, Some(OTHER), edit).is_err());
    assert_eq!(
        run(FileTool::Read, None, json!({"path":path}))?["content"],
        "<p>New value</p>\n<footer>Keep</footer>\n"
    );

    let delete = json!({"path":path});
    assert_eq!(
        run(FileTool::Delete, Some(DELETE), delete.clone())?["deleted"],
        true
    );
    run(FileTool::Write, Some(OTHER), write)?;
    assert_eq!(
        run(FileTool::Delete, Some(DELETE), delete)?["deleted"],
        true
    );
    assert_eq!(
        run(FileTool::Read, None, json!({"path":path}))?["version"],
        created["version"]
    );
    Ok(())
}

#[test]
fn recovers_a_mutation_interrupted_after_its_file_commit() -> Result<(), DaemonError> {
    let temp = tempfile::tempdir()?;
    let agent = Dir::open_ambient_dir(temp.path(), cap_std::ambient_authority())?;
    agent.create_dir(OPERATIONS)?;
    let operations = agent.open_dir(OPERATIONS)?;
    let result = json!({"path":"report.txt","version":version(b"updated"),"publish_path":"agents/1/report.txt"});
    let mutation = Mutation {
        before: Some(version(b"previous")),
        after: Some(version(b"updated")),
        result: result.clone(),
    };
    operations.write(format!("{EDIT}.intent"), serde_json::to_vec(&mutation)?)?;
    agent.write("report.txt", "updated")?;
    let edit = EditFile {
        path: "report.txt".into(),
        base_version: version(b"previous"),
        diff: String::new(),
    };
    assert_eq!(
        mutate(
            &agent,
            &agent,
            Path::new("agents/1"),
            EDIT,
            Change::Edit(edit)
        )?,
        result
    );
    assert_eq!(read(&agent, "report.txt", MAX_TEXT)?, b"updated");
    Ok(())
}

#[cfg(unix)]
#[test]
fn rejects_traversal_and_symlink_aliases() -> Result<(), DaemonError> {
    use std::os::unix::fs::symlink;

    let temp = tempfile::tempdir()?;
    let mut store = wakefold::WorkspaceStore::open(temp.path())?;
    let chat = wakefold::ChatId::new_v4();
    let workspace = store.open_run_workspace(chat, "author")?;
    let other = store.open_run_workspace(chat, "other")?;
    let other_dir = other.chat_root().join(other.agent_relative_directory());
    let root = workspace
        .chat_root()
        .join(workspace.agent_relative_directory());
    std::fs::write(other_dir.join("report.txt"), "private")?;
    symlink(&other_dir, root.join("other"))?;
    symlink(other_dir.join("report.txt"), root.join("link.txt"))?;
    std::fs::write(root.join("own.txt"), "own")?;
    symlink("own.txt", root.join("internal.txt"))?;
    let traversal = format!("../{}/report.txt", other.agent_id());
    for path in [
        traversal.as_str(),
        "other/report.txt",
        "link.txt",
        "internal.txt",
        "/report.txt",
        "./own.txt",
        ".WAKEFOLD-file-operations/lock",
    ] {
        assert!(
            FileTool::Read
                .run(&workspace, None, json!({"path":path}))
                .is_err()
        );
        assert!(
            FileTool::Write
                .run(
                    &workspace,
                    Some(WRITE),
                    json!({"path":path,"content":"oops"})
                )
                .is_err()
        );
        assert!(
            FileTool::Edit
                .run(
                    &workspace,
                    Some(EDIT),
                    json!({"path":path,"base_version":version(b"private"),"diff":""})
                )
                .is_err()
        );
        assert!(
            FileTool::Delete
                .run(&workspace, Some(DELETE), json!({"path":path}))
                .is_err()
        );
    }
    assert_eq!(
        std::fs::read_to_string(other_dir.join("report.txt"))?,
        "private"
    );
    assert_eq!(std::fs::read_to_string(root.join("own.txt"))?, "own");
    Ok(())
}

#[test]
fn previews_follow_only_declared_files_and_retain_last_readable_pair() -> Result<(), DaemonError> {
    let temp = tempfile::tempdir()?;
    let chat = wakefold::ChatId::new_v4();
    let mut store = wakefold::WorkspaceStore::open(temp.path())?;
    let workspace = store.open_run_workspace(chat, "weather")?;
    let other = store.open_run_workspace(chat, "other")?;
    let root = workspace.chat_root().parent().unwrap();
    let agent = open_agent(&workspace)?;
    let run = |tool: FileTool, key, args| tool.run(&workspace, Some(key), args);
    run(
        FileTool::Write,
        WRITE,
        json!({"path":"index.html","content":"<h1>Weather</h1>"}),
    )?;
    let initial = run(
        FileTool::Write,
        EDIT,
        json!({"path":"data.json","content":"25\n"}),
    )?;
    let definition = || {
        serde_json::from_value(
            json!({"path":"index.html","input_path":"data.json","title":"Weather"}),
        )
        .unwrap()
    };
    let result = crate::preview::register(
        &agent,
        &crate::private_workspace::open(&workspace)?,
        definition(),
    )?;
    assert_eq!(
        crate::preview::register(
            &agent,
            &crate::private_workspace::open(&workspace)?,
            definition()
        )?,
        result
    );
    let id = result["preview_id"].as_str().unwrap();
    let draft =
        || crate::dashboard::load_draft(root, chat, workspace.agent_id(), id).map(|v| v.unwrap());
    let listings = || crate::dashboard::list_drafts(root, chat);
    let original = listings()?.remove(0);
    assert_eq!(draft()?["input_text"], "25\n");
    assert!(crate::dashboard::load_draft(root, chat, other.agent_id(), id)?.is_none());
    let edit = |key, version: &Value, old, next| {
        run(
            FileTool::Edit,
            key,
            json!({"path":"data.json","base_version":version, "diff":format!("--- data.json\n+++ data.json\n@@ -1 +1 @@\n-{old}\n+{next}\n")}),
        )
    };
    let broken = edit(DELETE, &initial["version"], "25", "{")?;
    assert!(broken["preview_warning"].is_string());
    assert_eq!(draft()?["input_text"], "25\n");
    let updated = edit(OTHER, &broken["version"], "{", "42")?;
    assert_eq!(updated["kind"], "artifact_preview");
    assert_eq!(draft()?["input_text"], "42\n");
    let latest = listings()?.remove(0);
    assert_eq!(latest.view_revision, original.view_revision);
    assert_ne!(latest.input_revision, original.input_revision);
    assert!(
        crate::preview::register(
            &open_agent(&other)?,
            &crate::private_workspace::open(&other)?,
            definition()
        )
        .is_err()
    );
    Ok(())
}
