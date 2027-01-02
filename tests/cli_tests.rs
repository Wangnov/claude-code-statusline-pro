use assert_cmd::Command;
use claude_code_statusline_pro::storage::ProjectResolver;
use predicates::prelude::*;
use serde_json::{json, Value};
use std::fs;
use std::path::Path;
use tempfile::tempdir;

#[test]
#[allow(deprecated)]
fn cli_mock_scenario_runs() {
    let mut cmd = Command::cargo_bin("claude-code-statusline-pro").expect("binary available");
    let assert = cmd.arg("--mock").arg("dev").assert().success();
    assert.stdout(predicate::str::is_empty().not());
}

#[test]
#[allow(deprecated)]
fn cli_config_init_force_creates_files() {
    let temp_home = tempdir().expect("create temp home");
    let mut cmd = Command::cargo_bin("claude-code-statusline-pro").expect("binary available");
    let project_dir = temp_home.path().join("workspace");
    fs::create_dir_all(&project_dir).expect("create project dir");

    cmd.env("HOME", temp_home.path())
        .arg("config")
        .arg("init")
        .arg(project_dir.to_str().unwrap())
        .arg("--with-components")
        .arg("--yes")
        .arg("--theme")
        .arg("classic")
        .assert()
        .success();

    let hashed = ProjectResolver::hash_global_path(project_dir.to_str().unwrap());
    let config_path = temp_home
        .path()
        .join(".claude")
        .join("projects")
        .join(hashed)
        .join("statusline-pro")
        .join("config.toml");
    assert!(config_path.exists(), "project config not created");

    let components_dir = config_path.parent().unwrap().join("components");
    assert!(components_dir.exists(), "components directory missing");
}

const CODEX_THREAD_ID: &str = "01a1ec19-38a7-7822-9682-6222aa051674";

#[test]
#[allow(deprecated)]
fn tokens_total_matches_auto_compact_percentage() {
    let render = |used_percentage: u64| {
        let home = tempdir().expect("create temp home");
        let input = json!({
            "model": {"id": "claude-opus-5-6", "display_name": "Opus 5.6"},
            "context_window": {
                "context_window_size": 1_000_000,
                "used_percentage": used_percentage,
                "current_usage": {"input_tokens": 2, "cache_read_input_tokens": 162_730}
            }
        });
        let output = Command::cargo_bin("claude-code-statusline-pro")
            .expect("binary available")
            .current_dir(home.path())
            .env("HOME", home.path())
            .env("CLAUDE_CODE_AUTO_COMPACT_WINDOW", "200000")
            .args(["--preset", "T", "--theme", "classic", "--no-colors"])
            .write_stdin(input.to_string())
            .output()
            .expect("render statusline");
        assert!(output.status.success());
        String::from_utf8(output.stdout).expect("utf-8 stdout")
    };

    let compact = render(81);
    assert!(compact.contains("81.0% (162.7k/200k)"), "{compact:?}");
    let full = render(16);
    assert!(full.contains("16.0% (162.7k/1000k)"), "{full:?}");
}

/// 向 `codex-mcp` 逐行发送消息，返回解析后的全部回复。
#[allow(deprecated)]
fn codex_mcp(home: &Path, messages: &[&str]) -> Vec<Value> {
    let output = Command::cargo_bin("claude-code-statusline-pro")
        .expect("binary available")
        .current_dir(home)
        .env("HOME", home)
        .env_remove("CODEX_HOME")
        .env_remove("NO_COLOR")
        .arg("codex-mcp")
        .write_stdin(messages.join("\n") + "\n")
        .output()
        .expect("run codex-mcp");
    assert!(output.status.success());
    String::from_utf8(output.stdout)
        .expect("utf-8 stdout")
        .lines()
        .map(|line| serde_json::from_str(line).expect("JSON-RPC reply"))
        .collect()
}

fn write_user_config(home: &Path, content: &str) {
    let dir = home.join(".claude/statusline-pro");
    fs::create_dir_all(&dir).expect("create config dir");
    fs::write(dir.join("config.toml"), content).expect("write config");
}

fn codex_snapshot(home: &Path) -> Value {
    json!({
        "account": {"rate_limits": [{
            "limit_id": "codex",
            "limit_name": null,
            "primary_limit": {"used_percent": 12, "window_minutes": 10_080, "resets_at": null},
            "secondary_limit": {"used_percent": 42, "window_minutes": 300, "resets_at": null}
        }]},
        "thread": {
            "id": CODEX_THREAD_ID,
            "name": null,
            "agent": {"state": "waiting"},
            "model": {
                "id": "gpt-test",
                "display_name": "gpt-test",
                "provider": "openai",
                "reasoning_level": "high"
            },
            "workspace": {"cwd": home},
            "usage": {"context": {
                "context_window_size": 400_000,
                "used_tokens": 120_000,
                "used_percentage": 28
            }}
        }
    })
}

fn read_codex_tree(home: &Path, snapshot: &Value) -> Value {
    let request = json!({
        "jsonrpc": "2.0", "id": 1, "method": "resources/read",
        "params": {
            "uri": "ui://ccsp/footer",
            "_meta": {"com.openai/codex-statusline-state": snapshot}
        }
    });
    let replies = codex_mcp(home, &[&request.to_string()]);
    let content = &replies[0]["result"]["contents"][0];
    assert_eq!(content["uri"], "ui://ccsp/footer");
    assert_eq!(content["mimeType"], "application/json");
    serde_json::from_str(content["text"].as_str().expect("text resource")).expect("UI tree")
}

fn tree_text(node: &Value) -> String {
    node.as_str().map_or_else(
        || {
            node["children"]
                .as_array()
                .into_iter()
                .flatten()
                .map(tree_text)
                .collect()
        },
        str::to_string,
    )
}

/// 返回直接包含该文本的节点颜色。
fn text_color(node: &Value, needle: &str) -> Option<String> {
    let children = node["children"].as_array()?;
    if children
        .iter()
        .any(|child| child.as_str().is_some_and(|text| text.contains(needle)))
    {
        return node["props"]["color"].as_str().map(str::to_string);
    }
    children.iter().find_map(|child| text_color(child, needle))
}

#[test]
fn codex_mcp_advertises_readable_statusline() {
    let home = tempdir().expect("create temp home");
    let replies = codex_mcp(
        home.path(),
        &[
            r#"{"jsonrpc":"2.0","id":"a","method":"initialize","params":{}}"#,
            r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
            r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#,
            r#"{"jsonrpc":"2.0","id":3,"method":"resources/list"}"#,
        ],
    );

    assert_eq!(replies.len(), 3, "notifications must not be answered");
    assert_eq!(replies[0]["id"], "a");
    assert_eq!(replies[0]["result"]["protocolVersion"], "2025-06-18");
    assert!(replies[0]["result"]["capabilities"]["resources"].is_object());

    let entrypoint = &replies[1]["result"]["tools"][0]["_meta"]["openai/ui"]["entrypoints"][0];
    assert_eq!(entrypoint["type"], "statusline");
    assert_eq!(
        entrypoint["resourceUri"],
        replies[2]["result"]["resources"][0]["uri"]
    );
}

#[test]
fn codex_mcp_reports_protocol_errors() {
    let home = tempdir().expect("create temp home");
    let replies = codex_mcp(
        home.path(),
        &[
            "not json",
            r#"{"id":1}"#,
            r#"{"id":2,"method":"unknown"}"#,
            r#"{"id":3,"method":"tools/call","params":{"name":"unknown"}}"#,
            r#"{"id":4,"method":"resources/read","params":{"uri":"ui://other"}}"#,
            r#"{"id":5,"method":"resources/read","params":{"uri":"ui://ccsp/footer"}}"#,
            r#"{"id":6,"method":"ping"}"#,
        ],
    );

    let codes: Vec<_> = replies
        .iter()
        .map(|reply| reply["error"]["code"].as_i64())
        .collect();
    assert_eq!(
        codes,
        [
            Some(-32700),
            Some(-32600),
            Some(-32601),
            Some(-32602),
            Some(-32602),
            Some(-32602),
            None
        ]
    );
}

#[test]
fn codex_mcp_renders_snapshot_with_user_config() {
    let home = tempdir().expect("create temp home");
    write_user_config(
        home.path(),
        r#"
preset = "MTURS"
theme = "classic"

[style]
enable_emoji = false
enable_nerd_font = false

[components.model]
text_color = "cyan"

[components.tokens]
show_gradient = true
"#,
    );

    let mut snapshot = codex_snapshot(home.path());
    let tree = read_codex_tree(home.path(), &snapshot);
    let text = tree_text(&tree);
    for expected in [
        "gpt-test high",
        "30.0%",
        "120.0k/400k",
        "5h 42%",
        "7d 12%",
        "Tool",
    ] {
        assert!(text.contains(expected), "missing {expected:?} in {text:?}");
    }
    assert_eq!(text_color(&tree, "gpt-test").as_deref(), Some("#34e2e2"));
    assert!(text_color(&tree, "█").is_some_and(|color| color.starts_with('#')));
    assert!(!text.contains('$'), "unknown cost must be hidden: {text:?}");

    snapshot["thread"]["usage"]["cost"] = json!({"total_cost_usd": 1.234});
    let text = tree_text(&read_codex_tree(home.path(), &snapshot));
    assert!(text.contains("$1.23"), "missing cost in {text:?}");

    let claude_files: Vec<_> = fs::read_dir(home.path().join(".claude"))
        .expect("read .claude")
        .chain(fs::read_dir(home.path().join(".claude/statusline-pro")).expect("read config dir"))
        .map(|entry| entry.expect("dir entry").file_name())
        .collect();
    assert_eq!(claude_files, ["statusline-pro", "config.toml"]);
}

#[test]
fn codex_mcp_sets_background_on_rows() {
    let home = tempdir().expect("create temp home");
    write_user_config(
        home.path(),
        r#"
preset = "M"
theme = "powerline"

[style]
enable_nerd_font = true
"#,
    );

    let tree = read_codex_tree(home.path(), &codex_snapshot(home.path()));
    let segments = tree["children"][0]["children"].as_array().expect("row");
    let model = segments
        .iter()
        .find(|segment| tree_text(segment).contains("gpt-test"))
        .expect("model segment");
    assert_eq!(model["type"], "row");
    assert!(model["props"]["background"]
        .as_str()
        .is_some_and(|color| color.starts_with('#')));
}

#[test]
fn codex_mcp_measures_speed_without_tool_time() {
    let home = tempdir().expect("create temp home");
    write_user_config(home.path(), "preset = \"V\"\n");
    let sessions = home.path().join(".codex/sessions/2026/11/18");
    fs::create_dir_all(&sessions).expect("create sessions dir");
    // 首个请求 2 秒输出 100 tokens，随后工具执行 20 秒；末行尚未写完。
    fs::write(
        sessions.join(format!("rollout-2026-11-18T08-40-38-{CODEX_THREAD_ID}.jsonl")),
        concat!(
            r#"{"timestamp":"2026-11-18T00:00:00Z","type":"event_msg","payload":{"type":"task_started"}}"#, "\n",
            r#"{"timestamp":"2026-11-18T00:00:01Z","type":"response_item","payload":{"type":"message","role":"user"}}"#, "\n",
            r#"{"timestamp":"2026-11-18T00:00:03Z","type":"token_usage_record","payload":{"model":"gpt-test","usage":{"output_tokens":100}}}"#, "\n",
            r#"{"timestamp":"2026-11-18T00:00:23Z","type":"response_item","payload":{"type":"custom_tool_call_output"}}"#, "\n",
            r#"{"timestamp":"2026-11-18T00:00:23Z","type":"event_msg","payload":{"type":"token_count"}}"#, "\n",
            r#"{"timestamp":"2026-11-18T00:00:25Z","type":"token_usage"#,
        ),
    )
    .expect("write session log");

    let text = tree_text(&read_codex_tree(home.path(), &codex_snapshot(home.path())));
    assert!(text.contains("50 tok/s"), "unexpected speed in {text:?}");
}

#[test]
fn codex_mcp_shows_config_errors_in_footer() {
    let home = tempdir().expect("create temp home");
    write_user_config(home.path(), "theme = ");

    let text = tree_text(&read_codex_tree(home.path(), &codex_snapshot(home.path())));
    assert!(text.starts_with("ccsp: "), "unexpected footer {text:?}");
}
