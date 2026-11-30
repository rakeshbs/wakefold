//! Standalone HTML starter available in the command sandbox.

const VIEWER: &str = include_str!("dashboard/viewer.html");
const STATE_SLOT: &str = "__WAKEFOLD_DASHBOARD_STATE__";

/// An editable copy of the bundled viewer for the command sandbox.
pub(crate) fn starter_html() -> String {
    let state = serde_json::json!({
        "dashboard_id":"starter", "live":false,
        "view":{"title":"Overview","fields":{"category":"text","value":"number"},
                "filter":{"label":"Category","field":"category"},
                "panels":[{"type":"metric","id":"total","label":"Total","aggregate":"sum","value":"value"},
                          {"type":"bar","id":"breakdown","label":"By category","category":"category","value":"value"}]}
    });
    VIEWER.replacen(STATE_SLOT, &format!("{state:#}"), 1)
}
