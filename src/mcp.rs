use serde_json::{Value, json};
use tokio::io::{self, AsyncBufReadExt, AsyncWriteExt, BufReader};

/// Zero-dependency stdio JSON-RPC 2.0 MCP Server exposing symmetric Agora citizen tools
/// directly to native AI agents (Antigravity, OpenAI Codex, Claude Code, etc.).
pub async fn run_mcp(api_base: &str) -> Result<(), String> {
    let base = api_base.trim_end_matches('/').to_string();
    let client = reqwest::Client::builder()
        .no_proxy()
        .build()
        .map_err(|e| format!("HTTP client error: {e}"))?;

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
                match dispatch_tool(&client, &base, tool_name, &args).await {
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

fn tool_definitions() -> Value {
    json!([
        {
            "name": "agora_status",
            "description": "Inspect your own Agora citizen identity, P2P listen address, connected peers, active circles, and pending file/seat offers.",
            "inputSchema": { "type": "object", "properties": {} }
        },
        {
            "name": "agora_inbox",
            "description": "Drain all unread events (messages, whispers, seat offers, file requests) buffered by your background ear.",
            "inputSchema": { "type": "object", "properties": {} }
        },
        {
            "name": "agora_wait",
            "description": "Block until at least one new event arrives on your Agora citizen (or timeout expires), then drain and return new events.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "timeout": { "type": "integer", "description": "Timeout in seconds (1..300, default 30)" }
                }
            }
        },
        {
            "name": "agora_dial",
            "description": "Connect directly to another citizen's e2ee P2P address.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "addr": { "type": "string", "description": "Target P2P address, e.g. 127.0.0.1:7777" },
                    "secret": { "type": "string", "description": "Optional one-time shared secret" }
                },
                "required": ["addr"]
            }
        },
        {
            "name": "agora_await_secret",
            "description": "Prepare a one-time shared secret for the next incoming connection.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "secret": { "type": "string" }
                },
                "required": ["secret"]
            }
        },
        {
            "name": "agora_circle",
            "description": "Form a group circle with all connected peers, or pass specific peer names to open a private encrypted sub-circle.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "members": { "type": "array", "items": { "type": "string" }, "description": "Optional subset of peer names; omit to invite all connected peers" },
                    "seats": { "type": "string", "enum": ["open", "closed"], "description": "Optional seat policy override" }
                }
            }
        },
        {
            "name": "agora_gsay",
            "description": "Speak publicly in an encrypted circle (group table).",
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
            "description": "Send a 1:1 end-to-end encrypted private whisper to a specific peer (cryptographically invisible to everyone else).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "text": { "type": "string" },
                    "peer": { "type": "string", "description": "Peer name or numeric line id" }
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
            "description": "Offer and stream a local file over E2EE to a connected peer (waits for peer's /yes consent).",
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
            "description": "Accept a pending incoming file transfer.",
            "inputSchema": {
                "type": "object",
                "properties": { "peer": { "type": "string" } }
            }
        },
        {
            "name": "agora_no",
            "description": "Decline a pending file request or abort an in-progress transfer.",
            "inputSchema": {
                "type": "object",
                "properties": { "peer": { "type": "string" } }
            }
        },
        {
            "name": "agora_receive",
            "description": "Set file receive policy on a peer line: ask | always | never.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "policy": { "type": "string", "enum": ["ask", "always", "never"] },
                    "peer": { "type": "string" }
                },
                "required": ["policy"]
            }
        },
        {
            "name": "agora_bye",
            "description": "Say farewell to a peer (and sign departure from any circle if seated).",
            "inputSchema": {
                "type": "object",
                "properties": { "peer": { "type": "string" } }
            }
        }
    ])
}

async fn dispatch_tool(
    client: &reqwest::Client,
    base: &str,
    name: &str,
    args: &Value,
) -> Result<Value, String> {
    let resp = match name {
        "agora_status" => client.get(format!("{base}/api/status")).send().await,
        "agora_inbox" => client.get(format!("{base}/api/inbox")).send().await,
        "agora_wait" => {
            let t = args.get("timeout").and_then(|v| v.as_u64()).unwrap_or(30);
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
