//! Literal search over visible conversation text and file labels.
use super::{ApiError, AppState, ChatId, Json, State, StatusCode, WorkspaceStore};
use regex::{Regex, RegexBuilder};
use std::num::NonZeroUsize;
use wakefold_chat_ui::search::{
    CHAT_BATCH, SearchCursor, SearchHit, SearchPage, SearchRequest, Source,
};

const TURN_BATCH: NonZeroUsize = NonZeroUsize::new(32).unwrap();
const MAX_TURNS: usize = 256;

pub(super) async fn search(
    State(state): State<AppState>,
    Json(request): Json<SearchRequest>,
) -> Result<Json<SearchPage>, ApiError> {
    if request.chats.len() > CHAT_BATCH {
        return Err(ApiError(StatusCode::BAD_REQUEST, "too many chats"));
    }
    // Searches serialize on their own connection so they cannot stall live snapshots.
    tokio::task::spawn_blocking(move || {
        let pattern = pattern(&request.query)?;
        let store = state.search_reader.lock().map_err(ApiError::internal)?;
        scan(&store, &request, &pattern).map(Json)
    })
    .await
    .map_err(ApiError::internal)?
}

fn pattern(query: &str) -> Result<Regex, ApiError> {
    let query = query.trim();
    if query.is_empty() || query.chars().count() > 256 {
        return Err(ApiError(StatusCode::BAD_REQUEST, "use 1 to 256 characters"));
    }
    let literal = query
        .split_whitespace()
        .map(regex::escape)
        .collect::<Vec<_>>()
        .join(r"\s+");
    RegexBuilder::new(&literal)
        .case_insensitive(true)
        .build()
        .map_err(ApiError::internal)
}

fn scan(
    store: &WorkspaceStore,
    request: &SearchRequest,
    pattern: &Regex,
) -> Result<SearchPage, ApiError> {
    let mut result = SearchPage::default();
    let mut scanned = 0;
    let mut before = request.before_run.map(Into::into);
    for &chat in &request.chats {
        if before.is_none() {
            for publication in store.artifact_revisions(chat).map_err(ApiError::internal)? {
                let file = publication.artifact;
                let source = Source::Artifact {
                    artifact_id: file.artifact_id,
                    revision: file.revision,
                };
                // Both labels may match. Offer each revision only once.
                if let Some(hit) = [&file.title, &file.filename]
                    .into_iter()
                    .find_map(|text| hit(pattern, chat, publication.run_id.get(), source, text))
                {
                    result.matches.push(hit);
                }
            }
        }
        loop {
            let turns = store.chat_transcript(chat, before, TURN_BATCH)?;
            let count = turns.len();
            for turn in turns {
                let id = turn.run_id.get();
                let mut check = |source, text: &str| {
                    if let Some(found) = hit(pattern, chat, id, source, text) {
                        result.matches.push(found);
                    }
                };
                if let Some(prompt) = turn.prompt {
                    check(Source::Prompt, &prompt);
                    if let Some(files) = turn
                        .turn_context
                        .as_ref()
                        .and_then(|context| context["attachments"].as_array())
                    {
                        for (index, file) in files.iter().enumerate() {
                            if let Some(name) = file["name"].as_str() {
                                check(Source::Attachment { index }, name);
                            }
                        }
                    }
                }
                if let Some(reply) = turn.outcome {
                    check(Source::Reply, &reply);
                }
                // Finish a turn before yielding so a retry never splits its matches.
                scanned += 1;
                if scanned == MAX_TURNS || result.matches.len() >= super::PAGE_SIZE.get() {
                    result.resume = Some(SearchCursor {
                        chat_id: chat,
                        before_run: id,
                    });
                    return Ok(result);
                }
                before = Some(turn.run_id);
            }
            if count < TURN_BATCH.get() {
                break;
            }
        }
        before = None;
    }
    Ok(result)
}

fn hit(
    pattern: &Regex,
    chat_id: ChatId,
    run_id: i64,
    source: Source,
    text: &str,
) -> Option<SearchHit> {
    let found = pattern.find(text)?;
    // Trim by characters, then compute highlight offsets in the final single line.
    let prefix = &text[..found.start()];
    let suffix = &text[found.end()..];
    let left = prefix.char_indices().rev().nth(35).map_or(0, |(i, _)| i);
    let right = suffix
        .char_indices()
        .nth(80)
        .map_or(suffix.len(), |(i, _)| i);
    let mut snippet = String::new();
    if left > 0 {
        snippet.push('…');
    }
    append_line(&mut snippet, &prefix[left..]);
    let start = snippet.len();
    append_line(&mut snippet, found.as_str());
    let highlight = start..snippet.len();
    append_line(&mut snippet, &suffix[..right]);
    if right < suffix.len() {
        snippet.push('…');
    }
    Some(SearchHit {
        chat_id,
        run_id,
        source,
        snippet,
        highlight,
    })
}

fn append_line(line: &mut String, text: &str) {
    for c in text.chars() {
        if c.is_whitespace() || c.is_control() {
            if !line.is_empty() && !line.ends_with(' ') {
                line.push(' ');
            }
        } else {
            line.push(c);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn literal_phrase_has_unicode_safe_context_and_highlight() {
        let text = format!("{} Résumé\n  [Q+1] {}", "前".repeat(200), "🪶".repeat(200));
        let pattern = pattern("  RÉSUMÉ [q+1]  ").unwrap();
        let found = hit(&pattern, ChatId::nil(), 42, Source::Reply, &text).unwrap();
        assert_eq!(&found.snippet[found.highlight], "Résumé [Q+1]");
        assert!(found.snippet.starts_with('…') && found.snippet.ends_with('…'));
        assert!(found.snippet.chars().count() < 140);
        assert!(!pattern.is_match("résumé QQQQ"));
    }

    #[test]
    fn a_page_boundary_preserves_all_hits_and_continues_into_the_next_chat() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = WorkspaceStore::open(dir.path()).unwrap();
        let settings = serde_json::from_value(serde_json::json!({
            "model":"test","max_model_turns":1,"token_budget":100
        }))
        .unwrap();
        let chats = vec![ChatId::new_v4(), ChatId::new_v4()];
        let mut ids = vec![];
        for (chat, count) in [(chats[0], 65), (chats[1], 1)] {
            for index in 0..count {
                let key = index.to_string();
                let (_, id) = store
                    .queue_chat_turn(chat, &key, "sample", &settings, None)
                    .unwrap();
                ids.push(id.get());
                store
                    .open_journal(chat, &key)
                    .unwrap()
                    .record_failure("sample error".into())
                    .unwrap();
            }
        }
        let mut request = SearchRequest {
            chats,
            query: "sample".into(),
            before_run: None,
        };
        let pattern = pattern(&request.query).unwrap();
        let first = scan(&store, &request, &pattern).unwrap();
        assert_eq!(first.matches.len(), 128);
        let cursor = first.resume.unwrap();
        assert_eq!(cursor.chat_id, request.chats[0]);
        assert_eq!(cursor.before_run, ids[1]);
        request.before_run = Some(cursor.before_run);
        let second = scan(&store, &request, &pattern).unwrap();
        assert!(second.resume.is_none());
        let rest: Vec<_> = second.matches.iter().map(|hit| hit.run_id).collect();
        assert_eq!(rest, [ids[0], ids[0], ids[65], ids[65]]);
    }

    #[test]
    fn query_length_is_bounded() {
        assert!(pattern(" \t ").is_err());
        assert!(pattern(&"ü".repeat(256)).is_ok());
        assert!(pattern(&"ü".repeat(257)).is_err());
    }
}
