use super::*;
use serde_json::json;

#[test]
fn validate_local_names_before_starting_configured_tools() -> Result<(), DaemonError> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("daemon.json");
    let load = |skill: &str, local: &str| -> Result<Config, DaemonError> {
        let config = json!({
            "state_directory":"state",
            "defaults":{"model":"test","max_model_turns":3,"token_budget":100},
            "skills":{(skill):{"description":"Inventory","tools":[
                {"kind":"mcp","server":"inventory","tool":"lookup.price","name":local},
                {"kind":"timer_wait"}
            ]}}
        });
        std::fs::write(&path, config.to_string())?;
        Config::load(&path)
    };
    for (skill, local, expected) in [
        ("my.tools", "lookup_price", "my.tools"),
        ("my-tools", "bad name", "bad name"),
        ("my-tools", "wait", "duplicate tool my-tools.wait"),
    ] {
        let Err(error) = load(skill, local) else {
            panic!("accepted {skill}.{local}");
        };
        assert!(error.to_string().contains(expected), "{error}");
    }
    // MCP names may contain dots when exposed through a valid local alias.
    load("my-tools", "lookup_price")?;
    Ok(())
}
