use std::process::Command;

#[test]
fn generated_keys_require_private_storage_or_explicit_reveal() {
    for words in [&["keys"][..], &["new", "Test"]] {
        let run = |extra: &[&str]| {
            Command::new(env!("CARGO_BIN_EXE_uplink"))
                .env_remove("UPLINK_KEY")
                .env_remove("UPLINK_ALLOW_V1")
                .args(words)
                .args(extra)
                .output()
                .unwrap()
        };
        let default = run(&[]);
        assert!(!default.status.success());
        assert!(default.stdout.is_empty());
        let path = std::env::temp_dir().join(format!(
            "uplink-output-{}-{}.key",
            std::process::id(),
            words[0]
        ));
        let file = ["--key-file", path.to_str().unwrap()];
        let saved = run(&file);
        assert!(
            saved.status.success(),
            "{}",
            String::from_utf8_lossy(&saved.stderr)
        );
        let key = std::fs::read_to_string(&path).unwrap();
        let secret = key.trim().strip_prefix("UPLINK_KEY=").unwrap();
        assert_eq!(secret.len(), 64);
        for out in [saved.stdout, saved.stderr] {
            let text = String::from_utf8(out).unwrap();
            assert!(!text.contains(secret) && !text.contains("UPLINK_KEY="));
        }
        assert!(!run(&["--show-key", "--key-file", file[1]]).status.success());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), key);
        std::fs::remove_file(&path).unwrap();
        let shown = run(&["--show-key"]);
        assert!(shown.status.success());
        assert!(String::from_utf8(shown.stdout)
            .unwrap()
            .lines()
            .any(|s| s.starts_with("UPLINK_KEY=")));
    }
}
