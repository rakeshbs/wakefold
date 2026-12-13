use std::process::Command;

#[test]
fn reports_daemon_and_linked_runtime_without_starting_a_server() {
    let expected = format!(
        "Paperwing Daemon {}\nWakefold Runtime {}\n",
        env!("CARGO_PKG_VERSION"),
        wakefold::VERSION
    );
    for flag in ["--version", "-V"] {
        let output = Command::new(env!("CARGO_BIN_EXE_wakefold"))
            .env_remove("OPENAI_API_KEY")
            .arg(flag)
            .output()
            .unwrap();
        assert!(output.status.success());
        assert_eq!(String::from_utf8(output.stdout).unwrap(), expected);
    }
}
