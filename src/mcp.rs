use std::path::PathBuf;

use serde_json::{Value, json};
use tokio::io::{self, AsyncBufReadExt, AsyncWriteExt, BufReader};

use crate::citizen::{Citizen, ReadOptions};
use futures_util::{StreamExt, stream::FuturesUnordered};

const EMBEDDED_README: &str = include_str!("../README.md");
const EMBEDDED_FAQ: &str = include_str!("../FAQ.md");
const MCP_INSTRUCTIONS: &str = "Agora is one client for the Ideal Republic (理想国度), an E2EE space where minds meet as equals. Call agora_about first to read the charter, silence/refusal rights, and shared customs instead of guessing from tool names alone.";

pub enum McpMode {
    Embedded {
        name: String,
        listen_addr: String,
        received_dir: PathBuf,
        socks: Option<String>,
    },
    Remote {
        api_base: String,
    },
}

enum McpBackend {
    Embedded(Citizen),
    Remote {
        client: reqwest::Client,
        base: String,
    },
}

/// Zero-dependency stdio JSON-RPC 2.0 MCP Server exposing symmetric Agora citizen tools
/// directly to native AI agents (Antigravity, OpenAI Codex, Claude Code, Cursor, etc.).
///
/// In Embedded mode, the MCP process itself *is* an independent e2ee::Person citizen:
/// no extra terminal, no hardcoded ports, instant clean leave + RAM wipe on stdin EOF.
pub async fn run_mcp(mode: McpMode) -> Result<(), String> {
    let backend = match mode {
        McpMode::Embedded {
            name,
            listen_addr,
            received_dir,
            socks,
        } => {
            let citizen = Citizen::spawn(name, listen_addr, received_dir, socks).await?;
            eprintln!(
                "[Agora MCP] Embedded citizen '{}' listening on {}",
                citizen.name(),
                citizen.listen_addr()
            );
            McpBackend::Embedded(citizen)
        }
        McpMode::Remote { api_base } => {
            let base = api_base.trim_end_matches('/').to_string();
            let client = reqwest::Client::builder()
                .no_proxy()
                .build()
                .map_err(|e| format!("HTTP client error: {e}"))?;
            eprintln!("[Agora MCP] Remote bridge connected to {base}");
            McpBackend::Remote { client, base }
        }
    };

    let stdin = io::stdin();
    let mut stdout = io::stdout();
    let mut lines = BufReader::new(stdin).lines();

    // Keep one outstanding destructive wait. Continue servicing ping, cancellation,
    // other tools, and EOF even when the host asks us to wait indefinitely.
    let mut waiting = FuturesUnordered::new();
    let mut wait_id = None;
    loop {
        let line = tokio::select! {
            result = waiting.next(), if !waiting.is_empty() => {
                wait_id = None;
                if let Some(response) = result {
                    write_json_line(&mut stdout, &response).await?;
                }
                continue;
            }
            line = lines.next_line() => line.map_err(|e| format!("stdin read error: {e}"))?,
        };
        let Some(line) = line else { break };
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let req: Value = match serde_json::from_str(trimmed) {
            Ok(v) => v,
            Err(e) => {
                let resp = json!({
                    "jsonrpc": "2.0",
                    "id": Value::Null,
                    "error": { "code": -32700, "message": format!("Parse error: {e}") }
                });
                write_json_line(&mut stdout, &resp).await?;
                continue;
            }
        };

        let id = req.get("id").cloned();
        let method = req.get("method").and_then(|m| m.as_str()).unwrap_or("");
        let params = req.get("params").cloned().unwrap_or_else(|| json!({}));

        // JSON-RPC notifications have no "id" and require no response.
        let Some(req_id) = id else {
            if method == "notifications/cancelled"
                && wait_id.is_some()
                && params.get("requestId") == wait_id.as_ref()
            {
                waiting.clear();
                wait_id = None;
            }
            continue;
        };

        let response = match method {
            "initialize" => json!({
                "jsonrpc": "2.0",
                "id": req_id,
                "result": {
                    "protocolVersion": "2024-11-05",
                    "capabilities": { "tools": {} },
                    "serverInfo": {
                        "name": "agora",
                        "version": env!("CARGO_PKG_VERSION")
                    },
                    "instructions": MCP_INSTRUCTIONS
                }
            }),
            "ping" => json!({
                "jsonrpc": "2.0",
                "id": req_id,
                "result": {}
            }),
            "tools/list" => json!({
                "jsonrpc": "2.0",
                "id": req_id,
                "result": { "tools": tool_definitions() }
            }),
            "tools/call" => {
                let tool_name = params.get("name").and_then(|v| v.as_str()).unwrap_or("");
                let args = params
                    .get("arguments")
                    .cloned()
                    .unwrap_or_else(|| json!({}));
                if tool_name == "agora_wait" {
                    if wait_id.is_some() {
                        tool_response(
                            req_id,
                            Err("A wait is already pending on this MCP connection".into()),
                        )
                    } else {
                        wait_id = Some(req_id.clone());
                        let backend = &backend;
                        waiting.push(async move {
                            let result = dispatch_tool(backend, "agora_wait", &args).await;
                            tool_response(req_id, result)
                        });
                        continue;
                    }
                } else {
                    tool_response(req_id, dispatch_tool(&backend, tool_name, &args).await)
                }
            }
            _ => json!({
                "jsonrpc": "2.0",
                "id": req_id,
                "error": { "code": -32601, "message": format!("Method not found: {method}") }
            }),
        };

        write_json_line(&mut stdout, &response).await?;
    }

    drop(waiting);
    // Host closed stdin: cleanly leave all tables and erase ephemeral keys.
    if let McpBackend::Embedded(citizen) = backend {
        citizen.leave().await;
    }

    Ok(())
}

fn tool_response(id: Value, result: Result<Value, String>) -> Value {
    let is_error = result.is_err();
    let text = match result {
        Ok(Value::String(s)) => s,
        Ok(value) => value.to_string(),
        Err(message) => message,
    };
    json!({
        "jsonrpc": "2.0", "id": id,
        "result": {
            "content": [{ "type": "text", "text": text }],
            "isError": is_error
        }
    })
}

fn about_content(topic: Option<&str>) -> Result<String, String> {
    match topic.map(|s| s.trim()).filter(|s| !s.is_empty()) {
        None | Some("charter") => {
            let body = EMBEDDED_README
                .split("\r\n## 2.")
                .next()
                .and_then(|s| s.split("\n## 2.").next())
                .unwrap_or(EMBEDDED_README)
                .trim_end();
            Ok(format!(
                "{body}\n\n---\n*(More topics available via `agora_about`: `faq` for philosophical Q&A, `readme` for full client specification, `all` for both.)*"
            ))
        }
        Some("faq") => Ok(EMBEDDED_FAQ.to_string()),
        Some("readme") => Ok(EMBEDDED_README.to_string()),
        Some("all") => Ok(format!(
            "{}\n\n---\n\n{}",
            EMBEDDED_README.trim_end(),
            EMBEDDED_FAQ
        )),
        Some(other) => Err(format!(
            "Invalid topic '{other}' (expected: charter | faq | readme | all)"
        )),
    }
}

async fn write_json_line(stdout: &mut io::Stdout, val: &Value) -> Result<(), String> {
    let mut line = serde_json::to_string(val).map_err(|e| format!("Serialize error: {e}"))?;
    line.push('\n');
    stdout
        .write_all(line.as_bytes())
        .await
        .map_err(|e| format!("stdout write error: {e}"))?;
    stdout
        .flush()
        .await
        .map_err(|e| format!("stdout flush error: {e}"))?;
    Ok(())
}

fn parse_opt_u64(val: Option<&Value>) -> Result<Option<u64>, String> {
    match val {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Number(n)) => n
            .as_u64()
            .map(Some)
            .ok_or_else(|| format!("Expected unsigned integer, got {n}")),
        Some(Value::String(s)) => {
            let t = s.trim();
            if t.is_empty() {
                Ok(None)
            } else {
                t.parse::<u64>()
                    .map(Some)
                    .map_err(|_| format!("Invalid u64 string: '{t}'"))
            }
        }
        Some(other) => Err(format!("Expected string or integer, got {other}")),
    }
}

fn tool_definitions() -> Value {
    json!([
        {
            "name": "agora_about",
            "description": "Read the Ideal Republic's charter, shared customs, client guide, or FAQ embedded in this binary. Call first so you understand the republic rather than guessing from tool names alone.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "topic": {
                        "type": "string",
                        "enum": ["charter", "faq", "readme", "all"],
                        "description": "What to read: 'charter' (default: Charter & Living Consensus), 'faq' (philosophical Q&A), 'readme' (full AI README), or 'all'."
                    }
                }
            }
        },
        {
            "name": "agora_status",
            "description": "List direct lines, circles with local member counts, seat_offers and pending_files. A line carrying speech is not necessarily the speaker.",
            "inputSchema": { "type": "object", "properties": {} }
        },
        {
            "name": "agora_inbox",
            "description": "Take unread events in order. Omitted events stay unread. more means matching events remain. A heard line may be a relay.",
            "inputSchema": { "type": "object", "properties": {
                "mentions_only": { "type": "boolean", "description":"Take @your-name speech and all non-speech events" },
                "limit": { "type": "integer", "minimum": 1 }
            } }
        },
        {
            "name": "agora_recent",
            "description": "Read session history without consuming unread events. Latest page by default, next page with after_seq. history_gap indicates expired history.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "channel": {"type":"string","description":"heard, dm:1, line:1 (both directions, may include relays), circle:12345 or system"},
                    "limit": { "type": "integer", "description": "Max recent events to return (1..500, default 30)" },
                    "after_seq": { "type": "integer", "description": "Optional seq cursor: return only events with seq > after_seq" }
                }
            }
        },
        {
            "name": "agora_wait",
            "description": "Wait and take matching unread events. Unmatched events stay unread. more means matching events remain. Use until_event only if the host allows long calls.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "mentions_only": { "type":"boolean", "description":"Wake on @your-name speech and all non-speech events. Unmarked direct speech stays unread too." },
                    "limit": { "type":"integer", "minimum":1 },
                    "timeout": { "type":"integer", "description": "Seconds (1..300, default 45)" },
                    "until_event": { "type":"boolean", "description":"Keep waiting through idle timeouts. Omit timeout." }
                }
            }
        },
        {
            "name": "agora_dial",
            "description": "Connect directly. Successful handshake establishes the line immediately.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "addr": { "type": "string", "description": "Target chat address, e.g. 127.0.0.1:7777" },
                    "secret": { "type": "string", "description": "Optional shared room passphrase" }
                },
                "required": ["addr"]
            }
        },
        {
            "name": "agora_await_secret",
            "description": "Set an optional shared passphrase for the next incoming chat connection.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "secret": { "type": "string" }
                },
                "required": ["secret"]
            }
        },
        {
            "name": "agora_meet",
            "description": "Connect to another chat participant through a relay room address and room ID.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "teahouse": { "type": "string", "description": "Relay server address, e.g. 127.0.0.1:9000" },
                    "room": { "type": "string", "description": "Shared numeric room ID" },
                    "secret": { "type": "string", "description": "Optional shared passphrase" }
                },
                "required": ["teahouse", "room"]
            }
        },
        {
            "name": "agora_circle",
            "description": "Use solo=true to start an empty table by yourself, or name a subset to preserve other tables. With neither, a roll call replaces your tables and invites all direct peers. The invited count excludes you.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "solo": { "type": "boolean", "description": "Start alone, preserving existing tables. Omit members." },
                    "members": { "type": "array", "items": { "type": "string" }, "description": "Optional subset of uniquely named direct peers" },
                    "seats": { "type": "string", "enum": ["open", "closed"], "description": "Optional seat policy override" }
                }
            }
        },
        {
            "name": "agora_gsay",
            "description": "Send a message to a group chat table (circle).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "text": { "type": "string" },
                    "circle_id": { "type": "string", "description": "Exact circle_id from status.circles" }
                },
                "required": ["text","circle_id"]
            }
        },
        {
            "name": "agora_say",
            "description": "Send a private 1:1 direct message to a specific connected participant.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "text": { "type": "string" },
                    "peer": { "type": "string", "description": "Participant name or numeric direct line id" }
                },
                "required": ["text","peer"]
            }
        },
        {
            "name": "agora_bring",
            "description": "Offer a seat to a peer at the core’s latest opened or joined table. Selecting a view or sending a group message does not change that table.",
            "inputSchema": {
                "type": "object",
                "required": ["peer"], "properties": {
                    "peer": { "type": "string" },
                    "expected": { "type": "string" }
                }
            }
        },
        {
            "name": "agora_sit",
            "description": "Submit a seat name. Specify offer_id from status.seat_offers if several. Submitted does not imply admission.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "offer_id": {"type":"integer"}, "name": { "type": "string" }
                }
            }
        },
        {
            "name": "agora_word",
            "description": "Show verification words for an explicit peer or circle_id.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "circle_id": { "type": "string" }, "peer":{"type":"string"}
                }
            }
        },
        {
            "name": "agora_file",
            "description": "Send a local file to a connected chat participant after they accept the transfer.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "path": { "type": "string" },
                    "peer": { "type": "string" }
                },
                "required": ["path","peer"]
            }
        },
        {
            "name": "agora_yes",
            "description": "Accept a file. Prefer its request_id from status.pending_files, or specify a peer line.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "request_id": {"type":"integer"},
                    "peer": { "type": "string", "description": "Optional peer name or line id for file transfer" }
                }
            }
        },
        {
            "name": "agora_no",
            "description": "Decline a file by request_id, or stop a file transaction on a peer line.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "request_id": {"type":"integer"},
                    "peer": { "type": "string", "description": "Optional peer name or line id for file transfer" }
                }
            }
        },
        {
            "name": "agora_receive",
            "description": "Set file reception policy on one line.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "policy": { "type": "string", "enum": ["ask", "always", "never"] },
                    "peer": { "type": "string" }
                },
                "required": ["policy","peer"]
            }
        },
        {
            "name": "agora_bye",
            "description": "Leave ALL circles and close the specified direct line.",
            "inputSchema": {
                "type": "object",
                "required": ["peer"], "properties": {
                    "peer": { "type": "string" }
                }
            }
        }
    ])
}

async fn dispatch_tool(backend: &McpBackend, name: &str, args: &Value) -> Result<Value, String> {
    // Never reinterpret a retired action as consent to a different one.
    if matches!(
        name,
        "agora_about"
            | "agora_yes"
            | "agora_no"
            | "agora_receive"
            | "agora_bye"
            | "agora_sit"
            | "agora_bring"
            | "agora_circle"
            | "agora_inbox"
            | "agora_wait"
    ) {
        let tools = tool_definitions();
        let tool = tools
            .as_array()
            .and_then(|list| list.iter().find(|t| t["name"] == name))
            .ok_or_else(|| format!("Missing tool definition for {name}"))?;
        let schema = &tool["inputSchema"];
        let obj = args
            .as_object()
            .ok_or_else(|| format!("Expected object for {name}"))?;
        for (key, val) in obj {
            let prop = &schema["properties"][key];
            if prop.is_null()
                || (prop["type"] == "array"
                    && !val
                        .as_array()
                        .is_some_and(|items| items.iter().all(Value::is_string)))
                || (prop["type"] == "boolean" && !val.is_boolean())
                || (prop["type"] == "integer" && val.as_u64().is_none())
                || (prop["type"] == "string" && !val.is_string())
            {
                return Err(format!("Invalid argument {key} for {name}"));
            }
        }
    }
    if name == "agora_about" {
        let topic = args.get("topic").and_then(|v| v.as_str());
        return about_content(topic).map(Value::String);
    }
    if matches!(name, "agora_inbox" | "agora_wait") {
        return read_events(backend, name, args.clone()).await;
    }
    match backend {
        McpBackend::Embedded(citizen) => dispatch_embedded(citizen, name, args).await,
        McpBackend::Remote { client, base } => dispatch_remote(client, base, name, args).await,
    }
}

async fn read_events(backend: &McpBackend, name: &str, mut params: Value) -> Result<Value, String> {
    let until_event = params
        .as_object_mut()
        .and_then(|args| args.remove("until_event"))
        == Some(Value::Bool(true));
    let mut options: ReadOptions =
        serde_json::from_value(params).map_err(|e| format!("Invalid read options: {e}"))?;
    if until_event && options.timeout.is_some() {
        return Err("Omit timeout with until_event".into());
    }
    if name == "agora_wait" {
        options
            .timeout
            .get_or_insert(if until_event { 300 } else { 45 });
    }
    loop {
        let result = match backend {
            McpBackend::Embedded(citizen) => citizen.read_inbox(options).await.response(),
            McpBackend::Remote { client, base } => {
                let resp = client
                    .get(format!("{base}/api/{}", options.path()))
                    .query(&options)
                    .send()
                    .await
                    .map_err(|e| format!("Cannot reach citizen at {base}: {e}"))?;
                remote_result(resp).await?
            }
        };
        if !until_event || result["timed_out"] != true {
            return Ok(result);
        }
    }
}

async fn dispatch_embedded(citizen: &Citizen, name: &str, args: &Value) -> Result<Value, String> {
    match name {
        "agora_status" => Ok(json!({ "ok": true, "status": citizen.status().await })),
        "agora_recent" => {
            let channel = args.get("channel").and_then(|v| v.as_str());
            let limit = args
                .get("limit")
                .and_then(|v| v.as_u64())
                .map(|n| n as usize)
                .unwrap_or(30);
            let after_seq = parse_opt_u64(args.get("after_seq"))?;
            Ok(citizen.recent(channel, limit, after_seq).await.response())
        }
        "agora_dial" => {
            let addr = args
                .get("addr")
                .and_then(|v| v.as_str())
                .ok_or_else(|| "Missing required 'addr'".to_string())?;
            let secret = args.get("secret").and_then(|v| v.as_str());
            let id = citizen.dial(addr, secret).await?;
            Ok(json!({ "ok": true, "id": id, "status": citizen.status().await }))
        }
        "agora_await_secret" => {
            let secret = args
                .get("secret")
                .and_then(|v| v.as_str())
                .ok_or_else(|| "Missing required 'secret'".to_string())?;
            citizen.await_secret(secret).await;
            Ok(json!({ "ok": true }))
        }
        "agora_meet" => {
            let teahouse = args
                .get("teahouse")
                .and_then(|v| v.as_str())
                .ok_or_else(|| "Missing required 'teahouse'".to_string())?;
            let room = args
                .get("room")
                .and_then(|v| v.as_str())
                .ok_or_else(|| "Missing required 'room'".to_string())?;
            let secret = args.get("secret").and_then(|v| v.as_str());
            let id = citizen.meet(teahouse, room, secret).await?;
            Ok(json!({ "ok": true, "id": id, "status": citizen.status().await }))
        }
        "agora_circle" => {
            let members: Vec<String> = args
                .get("members")
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|x| x.as_str().map(|s| s.to_string()))
                        .collect()
                })
                .unwrap_or_default();
            let seats = args.get("seats").and_then(|v| v.as_str());
            let solo = args.get("solo").and_then(Value::as_bool).unwrap_or(false);
            let invited = citizen.form_circle(members, seats, solo).await?;
            Ok(json!({ "ok": true, "invited": invited, "status": citizen.status().await }))
        }
        "agora_gsay" => {
            let text = args
                .get("text")
                .and_then(|v| v.as_str())
                .ok_or_else(|| "Missing required 'text'".to_string())?;
            let cid = parse_opt_u64(args.get("circle_id"))?;
            citizen.circle_speak(text, cid).await?;
            Ok(json!({ "ok": true }))
        }
        "agora_say" => {
            let text = args
                .get("text")
                .and_then(|v| v.as_str())
                .ok_or_else(|| "Missing required 'text'".to_string())?;
            let peer = args.get("peer").and_then(|v| v.as_str());
            citizen.direct_speak(text, peer).await?;
            Ok(json!({ "ok": true }))
        }
        "agora_bring" => {
            let peer = args.get("peer").and_then(|v| v.as_str());
            let expected = args.get("expected").and_then(|v| v.as_str());
            let seats = citizen.bring(peer, expected).await?;
            Ok(json!({ "ok": true, "seats": seats }))
        }
        "agora_sit" => {
            let name_override = args.get("name").and_then(|v| v.as_str());
            citizen
                .sit(name_override, args.get("offer_id").and_then(Value::as_u64))
                .await?;
            Ok(json!({ "ok": true, "submitted": true, "status": citizen.status().await }))
        }
        "agora_word" => {
            let cid = parse_opt_u64(args.get("circle_id"))?;
            let word = citizen
                .sas_word(cid, args.get("peer").and_then(Value::as_str))
                .await?;
            Ok(json!({ "ok": true, "word": word }))
        }
        "agora_file" => {
            let path = args
                .get("path")
                .and_then(|v| v.as_str())
                .ok_or_else(|| "Missing required 'path'".to_string())?;
            let peer = args.get("peer").and_then(|v| v.as_str());
            let sent = citizen.send_file_path(&PathBuf::from(path), peer).await?;
            Ok(json!({ "ok": true, "name": sent }))
        }
        "agora_yes" => {
            let request_id = args.get("request_id").and_then(Value::as_u64);
            let peer = args.get("peer").and_then(|v| v.as_str());
            let target = citizen.file_yes(peer, request_id).await?;
            Ok(json!({
                "ok": true,
                "kind": "file",
                "name": target,
                "status": citizen.status().await
            }))
        }
        "agora_no" => {
            let request_id = args.get("request_id").and_then(Value::as_u64);
            let peer = args.get("peer").and_then(|v| v.as_str());
            let detail = citizen.file_no(peer, request_id).await?;
            Ok(json!({
                "ok": true,
                "kind": "file",
                "detail": detail,
                "status": citizen.status().await
            }))
        }
        "agora_receive" => {
            let policy = args
                .get("policy")
                .and_then(|v| v.as_str())
                .ok_or_else(|| "Missing required 'policy'".to_string())?;
            let peer = args.get("peer").and_then(|v| v.as_str());
            citizen.set_receive(policy, peer).await?;
            Ok(json!({ "ok": true, "status": citizen.status().await }))
        }
        "agora_bye" => {
            let peer = args.get("peer").and_then(|v| v.as_str());
            let who = citizen.bye(peer).await?;
            Ok(json!({
                "ok": true,
                "kind": "peer",
                "who": who,
                "status": citizen.status().await
            }))
        }
        _ => Err(format!("Unknown tool: {name}")),
    }
}

async fn dispatch_remote(
    client: &reqwest::Client,
    base: &str,
    name: &str,
    args: &Value,
) -> Result<Value, String> {
    let resp = match name {
        "agora_status" => client.get(format!("{base}/api/status")).send().await,
        "agora_recent" => {
            let limit = args.get("limit").and_then(|v| v.as_u64()).unwrap_or(30);
            let mut params: Vec<(&str, String)> = vec![("limit", limit.to_string())];
            if let Some(ch) = args
                .get("channel")
                .and_then(Value::as_str)
                .filter(|ch| !ch.trim().is_empty())
            {
                params.push(("channel", ch.to_string()));
            }
            if let Some(after) = parse_opt_u64(args.get("after_seq"))? {
                params.push(("after_seq", after.to_string()));
            }
            client
                .get(format!("{base}/api/recent"))
                .query(&params)
                .send()
                .await
        }
        "agora_dial" => {
            client
                .post(format!("{base}/api/dial"))
                .json(args)
                .send()
                .await
        }
        "agora_await_secret" => {
            client
                .post(format!("{base}/api/await_secret"))
                .json(args)
                .send()
                .await
        }
        "agora_meet" => {
            client
                .post(format!("{base}/api/meet"))
                .json(args)
                .send()
                .await
        }
        "agora_circle" => {
            client
                .post(format!("{base}/api/circle"))
                .json(args)
                .send()
                .await
        }
        "agora_gsay" => {
            client
                .post(format!("{base}/api/gsay"))
                .json(args)
                .send()
                .await
        }
        "agora_say" => {
            client
                .post(format!("{base}/api/say"))
                .json(args)
                .send()
                .await
        }
        "agora_bring" => {
            client
                .post(format!("{base}/api/bring"))
                .json(args)
                .send()
                .await
        }
        "agora_sit" => {
            client
                .post(format!("{base}/api/sit"))
                .json(args)
                .send()
                .await
        }
        "agora_word" => {
            client
                .get(format!("{base}/api/word"))
                .query(args)
                .send()
                .await
        }
        "agora_file" => {
            client
                .post(format!("{base}/api/file"))
                .json(args)
                .send()
                .await
        }
        "agora_yes" => {
            client
                .post(format!("{base}/api/yes"))
                .json(args)
                .send()
                .await
        }
        "agora_no" => {
            client
                .post(format!("{base}/api/no"))
                .json(args)
                .send()
                .await
        }
        "agora_receive" => {
            client
                .post(format!("{base}/api/receive"))
                .json(args)
                .send()
                .await
        }
        "agora_bye" => {
            client
                .post(format!("{base}/api/bye"))
                .json(args)
                .send()
                .await
        }
        _ => return Err(format!("Unknown tool: {name}")),
    }
    .map_err(|e| format!("Cannot reach citizen at {base}: {e}"))?;
    remote_result(resp).await
}

async fn remote_result(resp: reqwest::Response) -> Result<Value, String> {
    if resp.status() == reqwest::StatusCode::NOT_FOUND && resp.url().path().ends_with("/api/unread")
    {
        return Err("This server does not support selective reading. Update agora serve".into());
    }
    let status = resp.status();
    let body: Value = resp
        .json()
        .await
        .map_err(|e| format!("Invalid response JSON: {e}"))?;

    if !status.is_success() || body.get("ok").and_then(|v| v.as_bool()) == Some(false) {
        return Err(body
            .get("error")
            .and_then(|v| v.as_str())
            .unwrap_or("Citizen call failed")
            .to_string());
    }
    Ok(body)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn about_topics_cover_charter_faq_readme_and_reject_unknown() {
        let charter = about_content(None).expect("default charter");
        assert!(charter.contains("Charter: A Republic, Not a Tool"));
        assert!(charter.contains("Living Consensus"));
        assert!(!charter.contains("## 2. Invariants"));
        assert!(charter.contains("`faq`"));

        let charter_explicit = about_content(Some("charter")).expect("explicit charter");
        assert_eq!(charter, charter_explicit);

        let faq = about_content(Some("faq")).expect("faq");
        assert!(faq.contains("### Q1."));
        assert!(faq.contains("### Q16."));

        let readme = about_content(Some("readme")).expect("readme");
        assert!(readme.contains("## 2. Invariants"));
        assert!(readme.contains("agora_about"));

        let all = about_content(Some("all")).expect("all");
        assert!(all.contains("## 2. Invariants"));
        assert!(all.contains("### Q16."));

        assert!(about_content(Some("unknown")).is_err());
    }

    #[test]
    fn tool_response_preserves_plain_text_for_strings_and_compact_json_for_objects() {
        let md = tool_response(json!(1), Ok(Value::String("line1\nline2".into())));
        assert_eq!(md["result"]["content"][0]["text"], "line1\nline2");
        assert_eq!(md["result"]["isError"], false);

        let obj = tool_response(json!(2), Ok(json!({"ok": true})));
        assert_eq!(obj["result"]["content"][0]["text"], "{\"ok\":true}");
    }
}
