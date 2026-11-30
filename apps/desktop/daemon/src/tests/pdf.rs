//! Exercise the public PDF tools, publication and a follow-up against a restarted daemon.
use super::*;

const TEST: &str = "tests::pdf::published_reports_survive_restart_and_targeted_edits";
const FIRST: &str = "Create a two-page library attendance report.";
const SECOND: &str = "On page two, move the proposed Saturday opening time to 9 am.";

struct ReportProvider;

fn outcome<'a>(messages: &'a [Message], id: &str) -> &'a Value {
    messages
        .iter()
        .find_map(|m| match m {
            Message::Tool(t) if t.call_id.as_str() == id => Some(&t.value),
            _ => None,
        })
        .unwrap()
}

fn hours(time: &str) -> Value {
    json!({"id":"hours","heading":"Saturday opening hours","new_page":true,"blocks":[
        {"type":"paragraph","text":format!("Open the Central branch at {time} on Saturdays for a six-week trial. Record arrivals in the first hour to see whether the change serves readers who currently wait outside.")},
        {"type":"table","headers":["Week","What to record"],"rows":[["1–2","Count arrivals at the front desk in 15-minute intervals."],["3–4","Ask early visitors which service they came to use."],["5–6","Compare the counts with earlier Saturdays and review staffing."]]},
        {"type":"paragraph","text":"At the end of week six, compare visits during the extra hour with visits over the whole day. If the morning count rises while the daily total stays flat, the trial has changed when people come. A higher daily total would support extending the trial."}
    ]})
}

fn report() -> Value {
    json!({"title":"Library visits in autumn","sections":[
        {"id":"attendance","heading":"Visits by branch","blocks":[
            {"type":"paragraph","text":"Central recorded 420 more visits in October than in September. Riverside grew more slowly and Hilltop stayed nearly level. These illustrative counts measure visits, so a reader who comes twice counts twice."},
            {"type":"bar_chart","caption":"October visits","items":[{"label":"Central","value":1860},{"label":"Riverside","value":1210},{"label":"Hilltop","value":840}]},
            {"type":"table","headers":["Branch","September","October"],"rows":[["Central","1,440","1,860"],["Riverside","1,130","1,210"],["Hilltop","830","840"]]},
            {"type":"paragraph","text":"The Saturday trial focuses on Central because its increase accounts for most of the district’s growth. The monthly totals alone do not reveal which hours are busiest. The next page sets out how the branch can collect that evidence."}
        ]},hours("10 am")
    ]})
}

#[async_trait]
impl Provider for ReportProvider {
    async fn complete_response(
        &self,
        request: ModelRequest<'_>,
    ) -> Result<ModelResponse, ProviderError> {
        let messages = request.messages;
        let load = |id, name| ToolCall::new(id, "load_skill", json!({"name":name})).into();
        let source = "report.json";
        let render = |id| dispatch(id, "pdf.render", json!({"source_path":source})).into();
        Ok(match messages.last().unwrap() {
            Message::Developer(_) => load("load_pdf", "pdf"),
            Message::User(prompt) if prompt.contains(SECOND) => {
                dispatch("read", "artifacts.read_file", json!({"path":source})).into()
            }
            Message::Tool(t) => match t.call_id.as_str() {
                "load_pdf" => {
                    assert_eq!(t.value["tools"][0]["name"], "pdf.render");
                    load("load_artifacts", "artifacts")
                }
                "load_artifacts" => dispatch("write", "artifacts.write_file", json!({
                    "path":source, "content":serde_json::to_string_pretty(&report()).unwrap() + "\n",
                })).into(),
                "write" => render("render_first"),
                "render_first" => dispatch("publish_first", "artifacts.publish", json!({
                    "title":"Library visits", "path":t.value["path"]
                })).into(),
                "read" => edit_line("edit", source, &t.value, "10 am", "9 am").into(),
                "edit" => render("render_edit"),
                "render_edit" => dispatch("publish_edit", "artifacts.publish", json!({
                    "title":"Library visits", "path":t.value["path"], "artifact_id":outcome(messages, "publish_first")["artifact_id"]
                })).into(),
                "publish_first" | "publish_edit" => ModelResponse::Final("Report ready.".into()),
                id => panic!("unexpected tool result {id}"),
            },
            m => panic!("unexpected message {m:?}"),
        })
    }

    async fn stream_turn(
        &self,
        request: ModelRequest<'_>,
        _: &mut (dyn for<'c> FnMut(&'c str) + Send),
    ) -> Result<ModelTurn, ProviderError> {
        Ok(ModelTurn::new(
            self.complete_response(request).await?,
            Some(TokenUsage::new(2, 1)),
        ))
    }
}

async fn publish(
    client: &Client,
    addr: SocketAddr,
    chat: wakefold::ChatId,
    prompt: &str,
    key: &str,
) -> Result<(), DaemonError> {
    let run: Value = client
        .post(format!("http://{addr}/runs"))
        .json(&json!({"chat_id":chat,"run_key":key,"prompt":prompt}))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let id = run["run_id"].as_i64().unwrap();
    let (mut events, _) = connect_async(format!("ws://{addr}/runs/{id}/events?after=0")).await?;
    loop {
        let event = next_event(&mut events).await;
        match event["event"]["kind"].as_str() {
            Some("run_finished") => return Ok(()),
            Some("run_failed") => return Err(format!("PDF run failed: {event}").into()),
            _ => {}
        }
    }
}

#[tokio::test]
async fn published_reports_survive_restart_and_targeted_edits() -> Result<(), DaemonError> {
    if let Some(path) = std::env::var_os(CHILD_CONFIG) {
        let path = PathBuf::from(path);
        let runtime = Runtime::build(Config::load(&path)?, BTreeMap::new(), |_| {
            Ok(Box::new(ReportProvider))
        })
        .await?;
        let listener = TcpListener::bind(runtime.bind).await?;
        std::fs::write(
            path.parent().unwrap().join("listen"),
            listener.local_addr()?.to_string(),
        )?;
        return server::serve(listener, runtime, CancellationToken::new()).await;
    }
    tokio::time::timeout(Duration::from_secs(75), async {
        let state = tempfile::tempdir()?;
        let config = state.path().join("config.json");
        std::fs::write(&config, json!({"state_directory":"state","bind":"127.0.0.1:0","chat_titles":false,"defaults":{"model":"report-test","max_model_turns":8,"token_budget":100}}).to_string())?;
        let chat = wakefold::ChatId::new_v4();
        let client = Client::builder().no_proxy().build()?;
        let (first, addr) = launch(&config, TEST).await;
        publish(&client, addr, chat, FIRST, "first").await?;
        let url = |addr, rev| format!("http://{addr}/artifacts/1/revisions/{rev}?chat_id={chat}");
        let original = client.get(url(addr,1)).send().await?.error_for_status()?.bytes().await?;
        assert!(original.starts_with(b"%PDF-"));
        drop(first);
        let (_second, addr) = launch(&config, TEST).await;
        publish(&client, addr, chat, SECOND, "second").await?;
        assert_eq!(original,client.get(url(addr,1)).send().await?.error_for_status()?.bytes().await?);
        let edited = client.get(url(addr,2)).send().await?.error_for_status()?.bytes().await?;
        assert!(edited.starts_with(b"%PDF-") && edited != original);
        Ok::<_,DaemonError>(())
    }).await?
}
