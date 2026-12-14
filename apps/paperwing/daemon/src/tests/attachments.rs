use super::*;
use crate::files;
use continuation::{submit, until_event};
use wakefold::ChatId;

const TEST: &str = "tests::attachments::upload_resume_and_retry";
struct AttachmentProvider;

#[async_trait]
impl Provider for AttachmentProvider {
    async fn complete_response(
        &self,
        request: ModelRequest<'_>,
    ) -> Result<ModelResponse, ProviderError> {
        let prompt = request
            .messages
            .iter()
            .rev()
            .find_map(|message| match message {
                Message::User(text) => Some(text),
                _ => None,
            })
            .unwrap();
        let (question, data) = prompt.split_once("\n\n").expect("input metadata");
        let context: Value = serde_json::from_str(data).unwrap();
        assert!(data.len() < 2048 && !data.contains("SECRET"));
        let files = context["attachments"].as_array().unwrap();
        assert!(files.iter().all(|f| f.as_object().unwrap().len() == 4
            && f["path"].as_str().unwrap().starts_with("attachments/")));
        if question == "Again" {
            return Ok(ModelResponse::Final("Reopened".into()));
        }
        Ok(match request.messages.last().unwrap() {
            Message::Developer(_) => {
                ToolCall::new("load", "load_skill", json!({"name":"artifacts"})).into()
            }
            Message::Tool(result) if result.call_id.as_str() == "load" => dispatch(
                "read",
                "artifacts.read_file",
                json!({"path":files[0]["path"]}),
            )
            .into(),
            Message::Tool(result) if result.call_id.as_str() == "read" => {
                assert_eq!(result.value["content"], "SECRET");
                ModelResponse::Final(format!("Read one of {} files", files.len()))
            }
            other => panic!("unexpected message {other:?}"),
        })
    }

    async fn stream_turn(
        &self,
        request: ModelRequest<'_>,
        _: &mut (dyn for<'a> FnMut(&'a str) + Send),
    ) -> Result<ModelTurn, ProviderError> {
        Ok(ModelTurn::new(
            self.complete_response(request).await?,
            Some(TokenUsage::new(3, 1)),
        ))
    }
}

#[tokio::test]
async fn upload_resume_and_retry() {
    if let Some(path) = std::env::var_os(CHILD_CONFIG) {
        let path = PathBuf::from(path);
        let runtime = Runtime::build(Config::load(&path).unwrap(), BTreeMap::new(), |_| {
            Ok(Box::new(AttachmentProvider))
        })
        .await
        .unwrap();
        let listener = TcpListener::bind(runtime.bind).await.unwrap();
        std::fs::write(
            path.parent().unwrap().join("listen"),
            listener.local_addr().unwrap().to_string(),
        )
        .unwrap();
        server::serve(listener, runtime, CancellationToken::new())
            .await
            .unwrap();
        return;
    }
    tokio::time::timeout(Duration::from_secs(35), exercise())
        .await
        .unwrap();
}

async fn exercise() {
    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join("daemon.json");
    std::fs::write(
        &config,
        json!({
            "state_directory":"state","bind":"127.0.0.1:0","chat_titles":false,
            "attachment_limits":{"max_file_bytes":8,"max_message_bytes":10},
            "defaults":{"model":"test","max_model_turns":5,"token_budget":100}
        })
        .to_string(),
    )
    .unwrap();
    let client = Client::builder().no_proxy().build().unwrap();
    let (daemon, address) = launch(&config, TEST).await;
    let chat = ChatId::new_v4();
    let key = ChatId::new_v4();
    let batch = |address, key| format!("http://{address}/chats/{chat}/uploads/{key}");
    let file = |name: &str, bytes: &[u8]| json!({"name":name,"size_bytes":bytes.len(),"sha256":files::version(bytes)});
    let inputs = json!([
        file("same.txt", b"SECRET"),
        file("same.txt", &[0, 255, 1, 3]),
        file("other.xyzq", b"")
    ]);
    let post = |url, body: &Value| client.post(url).json(body).send();
    let put = |url, i, off, data: &'static [u8]| {
        client
            .put(format!("{url}/{i}?offset={off}"))
            .body(data)
            .send()
    };
    let request = json!({"chat_id":chat,"run_key":key,"prompt":"Read it","attachments":inputs});
    let url = batch(address, key);
    for name in ["..", "../file", "/tmp/escape", "a\\b", ""] {
        assert_eq!(
            post(url.clone(), &json!([file(name, b"x")]))
                .await
                .unwrap()
                .status(),
            StatusCode::BAD_REQUEST
        );
    }
    for invalid in [
        json!([file("a", b"123456789")]),
        json!([file("a", b"12345678"), file("b", b"123")]),
    ] {
        assert_eq!(
            post(url.clone(), &invalid).await.unwrap().status(),
            StatusCode::PAYLOAD_TOO_LARGE
        );
    }
    assert_eq!(
        post(url.clone(), &inputs)
            .await
            .unwrap()
            .json::<Value>()
            .await
            .unwrap(),
        json!([0, 0, 0])
    );
    assert!(
        put(url.clone(), 0, 0, b"SEC")
            .await
            .unwrap()
            .status()
            .is_success()
    );
    assert_eq!(
        put(url.clone(), 0, 0, b"SEC").await.unwrap().status(),
        StatusCode::CONFLICT
    );
    assert_eq!(
        put(url.clone(), 0, 3, b"RETX").await.unwrap().status(),
        StatusCode::CONFLICT
    );
    assert_eq!(
        post(format!("http://{address}/runs"), &request)
            .await
            .unwrap()
            .status(),
        StatusCode::BAD_REQUEST
    );
    assert!(chat_list(&client, address).await.is_empty());
    drop(daemon);

    let (daemon, address) = launch(&config, TEST).await;
    let url = batch(address, key);
    assert_eq!(
        post(url.clone(), &inputs)
            .await
            .unwrap()
            .json::<Value>()
            .await
            .unwrap(),
        json!([3, 0, 0])
    );
    assert!(
        put(url.clone(), 0, 3, b"RET")
            .await
            .unwrap()
            .status()
            .is_success()
    );
    assert!(
        put(url.clone(), 1, 0, b"oops")
            .await
            .unwrap()
            .status()
            .is_success()
    );
    assert_eq!(
        post(format!("http://{address}/runs"), &request)
            .await
            .unwrap()
            .status(),
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        post(url.clone(), &inputs)
            .await
            .unwrap()
            .json::<Value>()
            .await
            .unwrap(),
        json!([6, 0, 0])
    );
    assert!(
        put(url, 1, 0, &[0, 255, 1, 3])
            .await
            .unwrap()
            .status()
            .is_success()
    );
    let accepted = submit(&client, address, &request).await;
    let run = accepted["run_id"].as_i64().unwrap();
    assert_eq!(
        until_event(address, run, "run_finished").await["event"]["data"],
        "Read one of 3 files"
    );
    assert_eq!(chat_list(&client, address).await[0]["title"], "Read it");
    drop(daemon);

    let (_daemon, address) = launch(&config, TEST).await;
    assert_eq!(
        post(batch(address, key), &inputs)
            .await
            .unwrap()
            .json::<Value>()
            .await
            .unwrap(),
        json!([6, 4, 0])
    );
    assert_eq!(submit(&client, address, &request).await, accepted);
    let mut changed = request.clone();
    changed["attachments"][1] = file("same.txt", b"diff");
    assert_eq!(
        post(format!("http://{address}/runs"), &changed)
            .await
            .unwrap()
            .status(),
        StatusCode::CONFLICT
    );
    let runs = client
        .get(format!("http://{address}/chats/{chat}/runs"))
        .send()
        .await
        .unwrap()
        .json::<Vec<Value>>()
        .await
        .unwrap();
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0]["task"], "Read it");
    let attachments = &runs[0]["turn_context"]["attachments"];
    assert_eq!(attachments[0]["mime_type"], "text/plain");
    assert_eq!(attachments[2]["mime_type"], "application/octet-stream");
    let folder = dir.path().join(format!(
        "state/workspaces/{chat}/agents/{}",
        accepted["agent_id"]
    ));
    let read = |index: usize| {
        std::fs::read(folder.join(attachments[index]["path"].as_str().unwrap())).unwrap()
    };
    assert_eq!(read(0), b"SECRET");
    for (query, kind, snippet) in [
        ("READ IT", "prompt", "Read it"),
        ("one OF 3", "reply", "Read one of 3 files"),
        (".xyzq", "attachment", "other.xyzq"),
    ] {
        let hits = search_chat(&client, address, chat, query).await;
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0]["run_id"], run);
        assert_eq!(hits[0]["source"]["kind"], kind);
        assert_eq!(hits[0]["snippet"], snippet);
    }
    for private in [
        "SECRET",
        "attachments/",
        "text/plain",
        "artifacts.read_file",
    ] {
        assert!(
            search_chat(&client, address, chat, private)
                .await
                .is_empty()
        );
    }
    assert_eq!(read(1), [0, 255, 1, 3]);
    assert!(read(2).is_empty());
    assert_eq!(
        std::fs::read_dir(folder.join("attachments"))
            .unwrap()
            .count(),
        1
    );

    let next = ChatId::new_v4();
    let url = batch(address, next);
    let next_files = json!([file("CON.txt", b"")]);
    assert!(
        post(url.clone(), &next_files)
            .await
            .unwrap()
            .status()
            .is_success()
    );
    assert!(
        client
            .delete(&url)
            .send()
            .await
            .unwrap()
            .status()
            .is_success()
    );
    let followup = json!({"chat_id":chat,"run_key":next,"prompt":"Again","attachments":next_files});
    assert_eq!(
        post(format!("http://{address}/runs"), &followup)
            .await
            .unwrap()
            .status(),
        StatusCode::BAD_REQUEST
    );
    assert!(post(url, &next_files).await.unwrap().status().is_success());
    let second = submit(&client, address, &followup).await;
    assert_eq!(
        until_event(address, second["run_id"].as_i64().unwrap(), "run_finished").await["event"]["data"],
        "Reopened"
    );
    assert_eq!(read(0), b"SECRET");
}
