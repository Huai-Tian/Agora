use std::path::PathBuf;

use serde_json::{Value, json};
use tokio::io::{self, AsyncBufReadExt, AsyncWriteExt, BufReader};

use crate::citizen::Citizen;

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

    while let Some(line) = lines
        .next_line()
        .await
        .map_err(|e| format!("stdin read error: {e}"))?
    {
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
                    }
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
                let args = params.get("arguments").cloned().unwrap_or_else(|| json!({}));
                match dispatch_tool(&backend, tool_name, &args).await {
                    Ok(val) => {
                        let text =
                            serde_json::to_string_pretty(&val).unwrap_or_else(|_| val.to_string());
                        json!({
                            "jsonrpc": "2.0",
                            "id": req_id,
                            "result": {
                                "content": [{ "type": "text", "text": text }],
                                "isError": false
                            }
                        })
                    }
                    Err(err_msg) => json!({
                        "jsonrpc": "2.0",
                        "id": req_id,
                        "result": {
                            "content": [{ "type": "text", "text": err_msg }],
                            "isError": true
                        }
                    }),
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

    // Host closed stdin: cleanly leave all tables and erase ephemeral keys.
    if let McpBackend::Embedded(citizen) = backend {
        citizen.leave().await;
    }

    Ok(())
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
            "name": "agora_status",
            "description": "Inspect your own Agora citizen identity, P2P listen address, connected peers, active circles (with member rosters), incoming ringing calls, and pending file/seat offers.",
            "inputSchema": { "type": "object", "properties": {} }
        },
        {
            "name": "agora_inbox",
            "description": "Drain all unread chat events (direct messages, group messages, call requests, invitations, file offers) from your inbox.",
            "inputSchema": { "type": "object", "properties": {} }
        },
        {
            "name": "agora_recent",
            "description": "Read recent in-memory events from this session (RAM-only, cleared on exit) without modifying unread_count or draining inbox. Preserves original seq numbers and supports filtering by channel (dm:<id>, circle:<cid>, system), limit, and after_seq.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "channel": { "type": "string", "description": "Optional channel key, e.g. dm:1, circle:12345, or system" },
                    "limit": { "type": "integer", "description": "Max recent events to return (1..500, default 30)" },
                    "after_seq": { "type": "integer", "description": "Optional seq cursor: return only events with seq > after_seq" }
                }
            }
        },
        {
            "name": "agora_wait",
            "description": "Wait for the next chat event (message, call request, invitation, or file offer) up to timeout seconds, then return unread events.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "timeout": { "type": "integer", "description": "Timeout in seconds (1..300, default 45)" }
                }
            }
        },
        {
            "name": "agora_dial",
            "description": "Connect to another local or peer chat participant by address (waits up to 30s if callee is in 'ask' consent mode).",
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
            "description": "Create a group chat table with all connected participants, or pass specific participant names for a smaller group.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "members": { "type": "array", "items": { "type": "string" }, "description": "Optional subset of participant names; omit to invite all connected peers" },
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
                    "circle_id": { "type": "string", "description": "Optional circle_id string when seated at multiple tables" }
                },
                "required": ["text"]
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
                "required": ["text"]
            }
        },
        {
            "name": "agora_bring",
            "description": "Offer a seat in the current circle to a directly connected peer.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "peer": { "type": "string" },
                    "expected": { "type": "string" }
                }
            }
        },
        {
            "name": "agora_sit",
            "description": "Accept a pending seat offer to join a circle.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "name": { "type": "string" }
                }
            }
        },
        {
            "name": "agora_word",
            "description": "Compute 12-digit SAS verification word(s) for current 1:1 line and/or circle.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "circle_id": { "type": "string" }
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
                "required": ["path"]
            }
        },
        {
            "name": "agora_yes",
            "description": "Accept a pending incoming call or file transfer. Pass call_id to accept a specific ringing call, peer to accept a file on a specific line, or omit both when only one request is pending.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "call_id": { "type": "integer", "description": "Optional incoming call id from CallRequested" },
                    "peer": { "type": "string", "description": "Optional peer name or line id for file transfer" }
                }
            }
        },
        {
            "name": "agora_no",
            "description": "Decline a ringing incoming call or decline/abort an active file transfer.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "call_id": { "type": "integer", "description": "Optional incoming call id to reject" },
                    "peer": { "type": "string", "description": "Optional peer name or line id for file transfer" }
                }
            }
        },
        {
            "name": "agora_receive",
            "description": "Set consent policy: ask | always | never. Use scope='call' for incoming direct calls (default ask) or scope='file' for file transfers on a line.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "policy": { "type": "string", "enum": ["ask", "always", "never"] },
                    "scope": { "type": "string", "enum": ["call", "file"], "description": "Defaults to 'file'" },
                    "peer": { "type": "string", "description": "Optional peer name or line id (when scope='file')" }
                },
                "required": ["policy"]
            }
        },
        {
            "name": "agora_bye",
            "description": "Say farewell to a 1:1 peer, or pass circle_id to leave only that circle while keeping 1:1 DMs open.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "peer": { "type": "string" },
                    "circle_id": { "type": "string", "description": "Optional circle_id to leave only that circle" }
                }
            }
        }
    ])
}

async fn dispatch_tool(backend: &McpBackend, name: &str, args: &Value) -> Result<Value, String> {
    match backend {
        McpBackend::Embedded(citizen) => dispatch_embedded(citizen, name, args).await,
        McpBackend::Remote { client, base } => dispatch_remote(client, base, name, args).await,
    }
}

async fn dispatch_embedded(citizen: &Citizen, name: &str, args: &Value) -> Result<Value, String> {
    match name {
        "agora_status" => Ok(json!({ "ok": true, "status": citizen.status().await })),
        "agora_inbox" => {
            let events = citizen.drain_inbox().await;
            Ok(json!({ "ok": true, "events": events }))
        }
        "agora_recent" => {
            let channel = args.get("channel").and_then(|v| v.as_str());
            let limit = args
                .get("limit")
                .and_then(|v| v.as_u64())
                .map(|n| n as usize)
                .unwrap_or(30);
            let after_seq = parse_opt_u64(args.get("after_seq"))?;
            let (events, unread_count) = citizen.recent(channel, limit, after_seq).await;
            Ok(json!({
                "ok": true,
                "events": events,
                "unread_count": unread_count
            }))
        }
        "agora_wait" => {
            let t = args.get("timeout").and_then(|v| v.as_u64()).unwrap_or(45);
            let (events, timed_out) = citizen.wait_inbox(t).await;
            Ok(json!({ "ok": true, "events": events, "timed_out": timed_out }))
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
            let invited = citizen.form_circle(members, seats).await?;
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
            citizen.sit(name_override).await?;
            Ok(json!({ "ok": true, "status": citizen.status().await }))
        }
        "agora_word" => {
            let cid = parse_opt_u64(args.get("circle_id"))?;
            let word = citizen.sas_word(cid).await?;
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
            let call_id = parse_opt_u64(args.get("call_id"))?;
            let peer = args.get("peer").and_then(|v| v.as_str());
            let (kind, target) = citizen.yes_unified(call_id, peer).await?;
            Ok(json!({
                "ok": true,
                "kind": kind,
                "name": target,
                "status": citizen.status().await
            }))
        }
        "agora_no" => {
            let call_id = parse_opt_u64(args.get("call_id"))?;
            let peer = args.get("peer").and_then(|v| v.as_str());
            let (kind, detail) = citizen.no_unified(call_id, peer).await?;
            Ok(json!({
                "ok": true,
                "kind": kind,
                "detail": detail,
                "status": citizen.status().await
            }))
        }
        "agora_receive" => {
            let policy = args
                .get("policy")
                .and_then(|v| v.as_str())
                .ok_or_else(|| "Missing required 'policy'".to_string())?;
            let scope = args.get("scope").and_then(|v| v.as_str());
            let peer = args.get("peer").and_then(|v| v.as_str());
            citizen.set_receive_scope(scope, policy, peer).await?;
            Ok(json!({ "ok": true, "status": citizen.status().await }))
        }
        "agora_bye" => {
            if let Some(cid) = parse_opt_u64(args.get("circle_id"))? {
                citizen.leave_circle(cid).await?;
                Ok(json!({
                    "ok": true,
                    "kind": "circle",
                    "circle_id": cid.to_string(),
                    "status": citizen.status().await
                }))
            } else {
                let peer = args.get("peer").and_then(|v| v.as_str());
                let who = citizen.bye(peer).await?;
                Ok(json!({
                    "ok": true,
                    "kind": "peer",
                    "who": who,
                    "status": citizen.status().await
                }))
            }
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
        "agora_inbox" => client.get(format!("{base}/api/inbox")).send().await,
        "agora_recent" => {
            let limit = args.get("limit").and_then(|v| v.as_u64()).unwrap_or(30);
            let mut params: Vec<(&str, String)> = vec![("limit", limit.to_string())];
            if let Some(ch) = args.get("channel").and_then(|v| v.as_str()) {
                if !ch.trim().is_empty() {
                    params.push(("channel", ch.to_string()));
                }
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
        "agora_wait" => {
            let t = args.get("timeout").and_then(|v| v.as_u64()).unwrap_or(45);
            client
                .get(format!("{base}/api/wait?timeout={t}"))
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
            let cid = args.get("circle_id").and_then(|v| {
                v.as_str()
                    .map(|s| s.to_string())
                    .or_else(|| v.as_u64().map(|n| n.to_string()))
            });
            let url = match cid {
                Some(id) if !id.is_empty() => format!("{base}/api/word?circle_id={id}"),
                _ => format!("{base}/api/word"),
            };
            client.get(url).send().await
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
