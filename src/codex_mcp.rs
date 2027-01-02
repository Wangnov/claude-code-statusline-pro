//! Codex 状态栏适配:以 stdio MCP server 的形式为 Codex 提供自定义状态栏。
//!
//! Codex 每次刷新都会用 `resources/read` 附带当前会话快照,这里把快照映射成
//! `InputData`,走与 Claude Code 相同的渲染管线,再把 ANSI 结果转成 Codex 的 UI 树。

use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use ansi_to_tui::IntoText;
use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use claude_code_statusline_pro::config::AutoDetect;
use claude_code_statusline_pro::core::{GeneratorOptions, InputData, StatuslineGenerator};
use claude_code_statusline_pro::storage::OutputSpeed;
use claude_code_statusline_pro::utils::home_dir;
use ratatui::style::Color;
use ratatui::text::Line;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::{load_runtime, Cli, Runtime};

const TOOL_NAME: &str = "statusline";
const RESOURCE_URI: &str = "ui://ccsp/footer";
const RESOURCE_MIME: &str = "application/json";
const STATE_KEY: &str = "com.openai/codex-statusline-state";

const FIVE_HOUR_MINUTES: i64 = 300;
const SEVEN_DAY_MINUTES: i64 = 10_080;

struct RpcError {
    code: i64,
    message: &'static str,
}

const PARSE_ERROR: RpcError = RpcError {
    code: -32700,
    message: "Parse error",
};
const INVALID_REQUEST: RpcError = RpcError {
    code: -32600,
    message: "Invalid request",
};
const METHOD_NOT_FOUND: RpcError = RpcError {
    code: -32601,
    message: "Method not found",
};
const INVALID_PARAMS: RpcError = RpcError {
    code: -32602,
    message: "Invalid params",
};

/// 在 stdio 上提供 MCP 服务,直到客户端关闭 stdin。
pub async fn serve(cli: &Cli) -> Result<()> {
    let mut session_logs = SessionLogs::default();
    let mut stdout = io::stdout();

    for line in io::stdin().lock().split(b'\n') {
        let Some(reply) = handle_message(cli, &mut session_logs, &line?).await else {
            continue;
        };
        writeln!(stdout, "{reply}")?;
        stdout.flush()?;
    }
    Ok(())
}

async fn handle_message(cli: &Cli, session_logs: &mut SessionLogs, line: &[u8]) -> Option<Value> {
    let (id, outcome) = match serde_json::from_slice::<Value>(line) {
        Err(_) => (Value::Null, Err(PARSE_ERROR)),
        Ok(request) => match request["method"].as_str() {
            None => (Value::Null, Err(INVALID_REQUEST)),
            Some(method) => {
                // 没有 id 的是通知,按 JSON-RPC 约定不回复。
                let id = request.get("id")?.clone();
                let outcome = respond(cli, session_logs, method, &request["params"]).await;
                (id, outcome)
            }
        },
    };

    Some(match outcome {
        Ok(result) => json!({"jsonrpc": "2.0", "id": id, "result": result}),
        Err(RpcError { code, message }) => {
            json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}})
        }
    })
}

async fn respond(
    cli: &Cli,
    session_logs: &mut SessionLogs,
    method: &str,
    params: &Value,
) -> Result<Value, RpcError> {
    match method {
        "initialize" => Ok(json!({
            "protocolVersion": "2025-06-18",
            "capabilities": {"tools": {}, "resources": {}},
            "serverInfo": {"name": "ccsp", "version": env!("CARGO_PKG_VERSION")},
        })),
        "ping" => Ok(json!({})),
        "tools/list" => Ok(json!({"tools": [{
            "name": TOOL_NAME,
            "title": "Claude Code Statusline Pro",
            "description": "Show the Claude Code Statusline Pro footer in Codex.",
            "inputSchema": {"type": "object", "properties": {}},
            "_meta": {"openai/ui": {"entrypoints": [
                {"type": "statusline", "resourceUri": RESOURCE_URI}
            ]}},
        }]})),
        "tools/call" if params["name"] == TOOL_NAME => Ok(json!({"content": [{
            "type": "text",
            "text": format!("The statusline resource is {RESOURCE_URI}."),
        }]})),
        "resources/list" => Ok(json!({"resources": [
            {"name": "footer", "uri": RESOURCE_URI, "mimeType": RESOURCE_MIME}
        ]})),
        "resources/templates/list" => Ok(json!({"resourceTemplates": []})),
        "resources/read" if params["uri"] == RESOURCE_URI => {
            let state = &params["_meta"][STATE_KEY];
            if !state["thread"].is_object() {
                return Err(INVALID_PARAMS);
            }
            // 返回 RPC 错误会让 Codex 停用状态栏,直到用户重新选择;
            // 把错误画出来,用户改好配置后下次刷新即可恢复。
            let tree = render(cli, session_logs, state)
                .await
                .unwrap_or_else(|err| error_tree(&err));
            Ok(json!({"contents": [{
                "uri": RESOURCE_URI,
                "mimeType": RESOURCE_MIME,
                "text": tree.to_string(),
            }]}))
        }
        "tools/call" | "resources/read" => Err(INVALID_PARAMS),
        _ => Err(METHOD_NOT_FOUND),
    }
}

async fn render(cli: &Cli, session_logs: &mut SessionLogs, state: &Value) -> Result<Value> {
    let thread = &state["thread"];

    // 项目级配置按进程工作目录查找。远程会话的目录在本机可能不存在,
    // 此时沿用当前目录即可,不影响用户级配置。
    if let Some(cwd) = thread["workspace"]["cwd"].as_str() {
        let _ = std::env::set_current_dir(cwd);
    }

    let Runtime {
        mut config,
        options,
        ..
    } = load_runtime(cli).await?;

    // Codex 会按终端能力自行降级颜色,而子进程拿不到 COLORTERM,自动检测必然偏低。
    if matches!(config.style.enable_colors, AutoDetect::Auto(_)) {
        config.style.enable_colors = AutoDetect::Bool(true);
    }

    let cost = &thread["usage"]["cost"]["total_cost_usd"];
    if cost.is_null() {
        // Codex 算不出费用时不会给出该字段,显示 $0.00 会误导。
        config.components.usage.base.enabled = false;
    }

    let speed = thread["id"]
        .as_str()
        .and_then(|thread_id| session_logs.output_speed(thread_id));
    let input = input_from_snapshot(state, speed)?;

    let options = GeneratorOptions {
        update_throttling: false,
        disable_cache: true,
        // Codex 会话不应写入 Claude Code 的会话与费用记录。
        preview_mode: true,
        ..options
    };
    let statusline = StatuslineGenerator::new(config, options)
        .generate(input)
        .await?;
    ui_tree(&statusline)
}

fn input_from_snapshot(state: &Value, speed: Option<f64>) -> Result<InputData> {
    let thread = &state["thread"];
    let usage = &thread["usage"];
    let context = &usage["context"];

    let status = match thread["agent"]["state"].as_str() {
        Some("working" | "thinking") => "thinking",
        Some("waiting") => "tool_use",
        _ => "ready",
    };

    serde_json::from_value(json!({
        "cwd": thread["workspace"]["cwd"],
        "model": {
            "id": thread["model"]["id"],
            "display_name": thread["model"]["display_name"],
        },
        "cost": {"total_cost_usd": usage["cost"]["total_cost_usd"]},
        "rate_limits": {
            "five_hour": rate_limit_window(state, FIVE_HOUR_MINUTES),
            "seven_day": rate_limit_window(state, SEVEN_DAY_MINUTES),
        },
        // 不传 Codex 的 `used_percentage`:它取整且扣除了固定基线,与旁边的用量数字对不上。
        "context_window": {
            "context_window_size": context["context_window_size"],
            "current_usage": {"input_tokens": context["used_tokens"]},
        },
        "effort": {"level": thread["model"]["reasoning_level"]},
        "status": status,
        "output_tokens_per_second": speed,
    }))
    .context("无法识别 Codex 状态快照")
}

fn rate_limit_window(state: &Value, minutes: i64) -> Option<Value> {
    state["account"]["rate_limits"]
        .as_array()?
        .iter()
        .flat_map(|limit| [&limit["primary_limit"], &limit["secondary_limit"]])
        .find(|window| window["window_minutes"] == minutes)
        .map(|window| {
            json!({
                "used_percentage": window["used_percent"],
                "resets_at": window["resets_at"],
            })
        })
}

/// 把 ANSI 状态栏转换成 Codex UI 树;没有内容时返回 `null` 以清空状态栏。
fn ui_tree(statusline: &str) -> Result<Value> {
    if statusline.is_empty() {
        return Ok(Value::Null);
    }
    let text = statusline.into_text().context("ANSI 解析失败")?;
    let rows: Vec<Value> = text.lines.iter().map(line_row).collect();
    Ok(json!({"type": "col", "props": {"gap": 0}, "children": rows}))
}

/// Codex 的背景色只能设置在 row 上,因此按背景色分段,每段一个文本块。
fn line_row(line: &Line<'_>) -> Value {
    let segments: Vec<Value> = line
        .spans
        .chunk_by(|a, b| a.style.bg == b.style.bg)
        .map(|segment| {
            let children: Vec<Value> = segment
                .chunk_by(|a, b| a.style.fg == b.style.fg)
                .map(|run| {
                    let content: String = run.iter().map(|span| span.content.as_ref()).collect();
                    codex_color(run[0].style.fg).map_or_else(
                        || json!(content),
                        |color| json!({"type": "text", "props": {"color": color}, "children": [content]}),
                    )
                })
                .collect();
            let text = json!({
                "type": "text",
                "props": {"preserveWhitespace": true},
                "children": children,
            });
            match codex_color(segment[0].style.bg) {
                Some(background) => json!({
                    "type": "row",
                    "props": {"gap": 0, "background": background},
                    "children": [text],
                }),
                None => text,
            }
        })
        .collect();
    json!({
        "type": "row",
        "props": {"gap": 0, "rowGap": 0, "wrap": "wrap"},
        "children": segments,
    })
}

/// classic 主题输出 16 色索引,其余颜色为 RGB。Codex 只有 8 个基础色名,亮色改用 Tango 调色板的 RGB。
fn codex_color(color: Option<Color>) -> Option<String> {
    const NAMES: [&str; 8] = [
        "black", "red", "green", "yellow", "blue", "magenta", "cyan", "white",
    ];
    // 亮黑取中灰而非 Tango 的 #555753,后者在深色终端上难以辨认。
    const BRIGHT: [&str; 8] = [
        "#808080", "#ef2929", "#8ae234", "#fce94f", "#729fcf", "#ad7fa8", "#34e2e2", "#eeeeec",
    ];
    match color? {
        Color::Rgb(r, g, b) => Some(format!("#{r:02x}{g:02x}{b:02x}")),
        Color::Indexed(index @ 0..=7) => Some(NAMES[usize::from(index)].to_string()),
        Color::Indexed(index @ 8..=15) => Some(BRIGHT[usize::from(index - 8)].to_string()),
        _ => None,
    }
}

fn error_tree(err: &anyhow::Error) -> Value {
    json!({"type": "text", "props": {"color": "red"}, "children": [format!("ccsp: {err:#}")]})
}

/// 各会话日志的增量读取进度。Codex 快照不含输出速度,只能从日志计算。
#[derive(Default)]
struct SessionLogs(HashMap<String, SessionLog>);

impl SessionLogs {
    /// 日志是 Codex 的私有格式且首条消息前不存在,读不到时只隐藏速度。
    fn output_speed(&mut self, thread_id: &str) -> Option<f64> {
        if !self.0.contains_key(thread_id) {
            let path = find_session_log(&sessions_dir()?, &format!("-{thread_id}.jsonl"))?;
            self.0.insert(thread_id.to_string(), SessionLog::new(path));
        }
        let log = self.0.get_mut(thread_id)?;
        log.read_new_lines().ok()?;
        log.speed.tokens_per_second()
    }
}

fn sessions_dir() -> Option<PathBuf> {
    let codex_home = std::env::var_os("CODEX_HOME")
        .map(PathBuf::from)
        .or_else(|| Some(home_dir()?.join(".codex")))?;
    Some(codex_home.join("sessions"))
}

fn find_session_log(dir: &Path, suffix: &str) -> Option<PathBuf> {
    fs::read_dir(dir).ok()?.flatten().find_map(|entry| {
        let path = entry.path();
        if path.is_dir() {
            find_session_log(&path, suffix)
        } else {
            entry
                .file_name()
                .to_string_lossy()
                .ends_with(suffix)
                .then_some(path)
        }
    })
}

struct SessionLog {
    path: PathBuf,
    offset: u64,
    speed: OutputSpeed,
}

#[derive(Deserialize)]
struct LogLine {
    timestamp: DateTime<Utc>,
    #[serde(rename = "type")]
    kind: String,
    payload: LogPayload,
}

#[derive(Deserialize)]
struct LogPayload {
    #[serde(rename = "type")]
    kind: Option<String>,
    role: Option<String>,
    model: Option<String>,
    usage: Option<LogUsage>,
}

#[derive(Deserialize)]
struct LogUsage {
    output_tokens: u32,
}

impl SessionLog {
    fn new(path: PathBuf) -> Self {
        Self {
            path,
            offset: 0,
            speed: OutputSpeed::default(),
        }
    }

    fn read_new_lines(&mut self) -> io::Result<()> {
        let mut reader = BufReader::new(File::open(&self.path)?);
        reader.seek(SeekFrom::Start(self.offset))?;

        let mut line = Vec::new();
        loop {
            line.clear();
            let read = reader.read_until(b'\n', &mut line)?;
            // 末尾没有换行说明 Codex 还没写完这一行,留到下次再读。
            if !line.ends_with(b"\n") {
                return Ok(());
            }
            self.offset += read as u64;
            if let Ok(entry) = serde_json::from_slice::<LogLine>(&line) {
                self.apply(&entry);
            }
        }
    }

    fn apply(&mut self, entry: &LogLine) {
        let payload = &entry.payload;
        match (entry.kind.as_str(), payload.kind.as_deref()) {
            // 模型响应一结束就会写入,早于工具执行完成;`token_count` 要等工具跑完才写,
            // 用它计时会把工具耗时算进去。
            ("token_usage_record", _) => {
                if let Some(usage) = &payload.usage {
                    self.speed.record_response(
                        payload.model.as_deref(),
                        usage.output_tokens,
                        entry.timestamp,
                    );
                }
            }
            ("event_msg", Some("task_started")) => self.speed.begin_request(entry.timestamp),
            ("response_item", Some(kind))
                if kind.ends_with("_output")
                    || (kind == "message" && payload.role.as_deref() == Some("user")) =>
            {
                self.speed.begin_request(entry.timestamp);
            }
            _ => {}
        }
    }
}
