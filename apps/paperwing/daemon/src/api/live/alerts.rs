//! Thresholds evaluate only committed dashboard data. Save their inbox
//! entries in the same manifest write as the new revision pointer.
use super::*;
use wakefold_chat_ui::live::{Metric, RuleChange, Summary};

const MAX_RULES: usize = 16;
const MAX_ALERTS: usize = 100;

fn number(value: &Value) -> Option<f64> {
    match value {
        Value::Array(rows) => Some(rows.len() as f64),
        Value::Number(n) => n
            .as_f64()
            .filter(|v| n.is_f64() || v.abs() < 9007199254740992.0),
        _ => None,
    }
}

pub(super) fn summary(data: &Value, previous: Option<&Value>) -> Summary {
    let mut changed_fields = 0;
    let mut metrics = Vec::new();
    for (field, value) in data.as_object().into_iter().flatten() {
        let old = previous.and_then(|before| before.get(field));
        if previous.is_some() && old != Some(value) {
            changed_fields += 1;
        }
        if let Some(current) = number(value)
            && !field.trim().is_empty()
            && field.len() <= 128
            && !field.contains(char::is_control)
        {
            metrics.push(Metric {
                field: field.clone(),
                count: value.is_array(),
                current,
                previous: old.and_then(number),
            });
        }
    }
    Summary {
        changed_fields,
        metrics,
    }
}

pub(super) fn record(
    board: &Dashboard,
    prior: &Value,
    next: &Value,
    alerts: &mut Vec<DashboardAlert>,
) {
    for rule in &board.rules {
        let (Some(previous), Some(current)) =
            (number(&prior[&rule.field]), number(&next[&rule.field]))
        else {
            continue;
        };
        if !rule.matches(previous) && rule.matches(current) {
            alerts.push(DashboardAlert {
                id: ChatId::new_v4(),
                dashboard: board.id,
                title: board.title.clone(),
                revision: board.revision,
                updated: board.updated,
                rule: rule.clone(),
                previous,
                current,
            });
        }
    }
    alerts.drain(..alerts.len().saturating_sub(MAX_ALERTS));
}

impl Dashboards {
    pub(super) async fn fields(&self, id: ChatId) -> Result<Value> {
        let dir = self.root.join(id.to_string());
        let manifest: Manifest = read(&dir.join(MANIFEST)).await?;
        let data: Revision =
            read(&dir.join(format!("{}.json", manifest.dashboard.revision))).await?;
        let fields: Vec<_> = summary(&data.data, None)
            .metrics
            .into_iter()
            .map(|m| json!({"field":m.field,"array_count":m.count}))
            .collect();
        Ok(json!({"fields":fields,"rules":manifest.dashboard.rules}))
    }

    pub(super) async fn edit_rule(
        &self,
        id: ChatId,
        title: Option<&str>,
        change: RuleChange,
    ) -> Result<Dashboard> {
        let guard = self.acquire(id)?;
        let dir = self.root.join(id.to_string());
        let mut manifest: Manifest = read(&dir.join(MANIFEST)).await?;
        let board = &mut manifest.dashboard;
        if title.is_some_and(|t| t != board.title) {
            return Err(ApiError(
                StatusCode::CONFLICT,
                "Check the dashboard title with dashboard.list.",
            ));
        }
        match change {
            RuleChange::Add { rule } => {
                if board.rules.contains(&rule) {
                    return Ok(manifest.dashboard);
                }
                if board.rules.len() >= MAX_RULES {
                    return Err(ApiError(
                        StatusCode::BAD_REQUEST,
                        "Remove an alert before adding more. Each dashboard supports 16 rules.",
                    ));
                }
                let data: Revision = read(&dir.join(format!("{}.json", board.revision))).await?;
                if !rule.threshold.is_finite()
                    || !summary(&data.data, None)
                        .metrics
                        .iter()
                        .any(|m| m.field == rule.field)
                {
                    return Err(ApiError(
                        StatusCode::BAD_REQUEST,
                        "Select a numeric field or array and a finite threshold.",
                    ));
                }
                board.rules.push(rule);
            }
            RuleChange::Remove { rule } => board.rules.retain(|r| r != &rule),
        }
        self.persist_edit(guard, dir, manifest).await
    }
}

pub(super) async fn update(
    State(state): State<AppState>,
    Path(id): Path<ChatId>,
    Json(change): Json<RuleChange>,
) -> Result<Json<Dashboard>> {
    Ok(Json(
        state
            .live
            .ok_or(MISSING)?
            .edit_rule(id, None, change)
            .await?,
    ))
}

pub(super) async fn inbox(State(state): State<AppState>) -> Result<Json<Vec<DashboardAlert>>> {
    let Some(service) = state.live else {
        return Ok(Json(Vec::new()));
    };
    let mut alerts: Vec<_> = service
        .manifests()
        .await?
        .into_iter()
        .flat_map(|m| m.alerts)
        .collect();
    alerts.sort_by_key(|a| std::cmp::Reverse((a.updated, a.revision, a.id)));
    Ok(Json(alerts))
}

pub(super) async fn dismiss(
    State(state): State<AppState>,
    Path((id, alert)): Path<(ChatId, ChatId)>,
) -> Result<StatusCode> {
    let service = state.live.ok_or(MISSING)?;
    let guard = service.acquire(id)?;
    let dir = service.root.join(id.to_string());
    let mut manifest: Manifest = read(&dir.join(MANIFEST)).await?;
    manifest.alerts.retain(|a| a.id != alert);
    service.persist_edit(guard, dir, manifest).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn compares_counts_and_rearms_only_after_leaving_the_condition() {
        let board:Dashboard=serde_json::from_value(json!({
            "id":ChatId::new_v4(),"chat":ChatId::new_v4(),"title":"Tickets","source":"Sheet",
            "revision":2,"updated":100,"error":null,
            "rules":[{"field":"rows","comparison":"above","threshold":1},{"field":"rate","comparison":"below","threshold":0.5}]
        })).unwrap();
        let before = json!({"rows":[1],"rate":0.5,"label":"old"});
        let after = json!({"rows":[1,2],"rate":0.4,"label":"new"});
        let summary = summary(&after, Some(&before));
        assert_eq!(summary.changed_fields, 3);
        assert_eq!(summary.metrics.len(), 2);
        let count = summary.metrics.iter().find(|m| m.count).unwrap();
        assert_eq!((count.previous, count.current), (Some(1.), 2.));
        let mut alerts = Vec::new();
        record(&board, &before, &after, &mut alerts);
        assert_eq!(alerts.len(), 2);
        record(&board, &after, &after, &mut alerts);
        record(&board, &after, &before, &mut alerts);
        assert_eq!(alerts.len(), 2);
        record(&board, &before, &after, &mut alerts);
        assert_eq!(alerts.len(), 4);
    }
}
