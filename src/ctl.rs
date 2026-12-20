use clap::Subcommand;
use serde_json::{Value, json};

#[derive(Subcommand, Debug)]
pub enum CtlCmd {
    /// Show own citizen identity, peers, circles, and pending offers
    Status,
    /// Drain all unread events accumulated by the background Ear
    Inbox,
    /// Read recent in-memory session events without consuming inbox or changing unread_count
    Recent {
        /// Optional channel filter (e.g. dm:1, circle:<id>, system)
        #[arg(short, long)]
        channel: Option<String>,
        /// Max number of recent events to return (1..500, default 30)
        #[arg(short, long, default_value_t = 30)]
        limit: usize,
        /// Optional cursor: return only events with seq > after_seq
        #[arg(long)]
        after_seq: Option<u64>,
    },
    /// Block until at least one new event arrives (real-time wake-up for AI citizens)
    Wait {
        /// Timeout in seconds (1..300)
        #[arg(short, long, default_value_t = 30)]
        timeout: u64,
    },
    /// Connect to another citizen's e2ee address
    Dial {
        addr: String,
        #[arg(short, long)]
        secret: Option<String>,
    },
    /// Prepare a one-time secret for the next incoming connection
    AwaitSecret { secret: String },
    /// Meet via a teahouse (--courier) room
    Meet {
        teahouse: String,
        room: String,
        #[arg(short, long)]
        secret: Option<String>,
    },
    /// Form a circle (group table) or a selective private sub-circle
    Circle {
        /// Optional peer names for selective sub-circle (empty = invite all connected peers)
        members: Vec<String>,
        /// Seat mode override: open | closed
        #[arg(long)]
        seats: Option<String>,
    },
    /// Speak in a circle (group table)
    Gsay {
        text: String,
        #[arg(short, long)]
        circle: Option<u64>,
    },
    /// Speak 1:1 privately with a peer
    Say {
        text: String,
        #[arg(short, long)]
        peer: Option<String>,
    },
    /// Switch 1:1 focus to a peer (by id or name)
    Talk { peer: String },
    /// Offer a seat in the current circle to a peer
    Bring {
        #[arg(short, long)]
        peer: Option<String>,
        #[arg(short, long)]
        expect: Option<String>,
    },
    /// Accept a pending seat offer
    Sit {
        #[arg(short, long)]
        name: Option<String>,
    },
    /// Display 12-digit SAS verification word(s)
    Word {
        #[arg(short, long)]
        circle: Option<u64>,
    },
    /// Offer and stream a local file to a peer
    File {
        path: String,
        #[arg(short, long)]
        peer: Option<String>,
    },
    /// Accept a pending incoming call or file transfer (unambiguous default; specify --call or --peer if multiple)
    Yes {
        #[arg(short, long)]
        call: Option<u64>,
        #[arg(short, long)]
        peer: Option<String>,
    },
    /// Decline an incoming call or decline/abort a file transfer
    No {
        #[arg(short, long)]
        call: Option<u64>,
        #[arg(short, long)]
        peer: Option<String>,
    },
    /// Set receive policy: ask | always | never (use --call for incoming calls, default is file policy on a line)
    Receive {
        policy: String,
        #[arg(long, default_value_t = false)]
        call: bool,
        #[arg(short, long)]
        peer: Option<String>,
    },
    /// Say farewell to a peer (or leave a single circle via --circle without closing 1:1 DMs)
    Bye {
        #[arg(short, long)]
        peer: Option<String>,
        #[arg(short, long)]
        circle: Option<u64>,
    },
}

pub async fn run_ctl(api_base: &str, cmd: CtlCmd) -> Result<(), String> {
    let base = api_base.trim_end_matches('/');
    let client = reqwest::Client::builder()
        .no_proxy()
        .build()
        .map_err(|e| format!("HTTP client error: {e}"))?;

    let resp = match cmd {
        CtlCmd::Status => client.get(format!("{base}/api/status")).send().await,
        CtlCmd::Inbox => client.get(format!("{base}/api/inbox")).send().await,
        CtlCmd::Recent {
            channel,
            limit,
            after_seq,
        } => {
            let mut params: Vec<(&str, String)> = vec![("limit", limit.to_string())];
            if let Some(ch) = channel {
                params.push(("channel", ch));
            }
            if let Some(after) = after_seq {
                params.push(("after_seq", after.to_string()));
            }
            client
                .get(format!("{base}/api/recent"))
                .query(&params)
                .send()
                .await
        }
        CtlCmd::Wait { timeout } => {
            client
                .get(format!("{base}/api/wait?timeout={timeout}"))
                .send()
                .await
        }
        CtlCmd::Dial { addr, secret } => {
            client
                .post(format!("{base}/api/dial"))
                .json(&json!({ "addr": addr, "secret": secret }))
                .send()
                .await
        }
        CtlCmd::AwaitSecret { secret } => {
            client
                .post(format!("{base}/api/await_secret"))
                .json(&json!({ "secret": secret }))
                .send()
                .await
        }
        CtlCmd::Meet {
            teahouse,
            room,
            secret,
        } => {
            client
                .post(format!("{base}/api/meet"))
                .json(&json!({ "teahouse": teahouse, "room": room, "secret": secret }))
                .send()
                .await
        }
        CtlCmd::Circle { members, seats } => {
            client
                .post(format!("{base}/api/circle"))
                .json(&json!({ "members": members, "seats": seats }))
                .send()
                .await
        }
        CtlCmd::Gsay { text, circle } => {
            client
                .post(format!("{base}/api/gsay"))
                .json(&json!({ "text": text, "circle_id": circle }))
                .send()
                .await
        }
        CtlCmd::Say { text, peer } => {
            client
                .post(format!("{base}/api/say"))
                .json(&json!({ "text": text, "peer": peer }))
                .send()
                .await
        }
        CtlCmd::Talk { peer } => {
            client
                .post(format!("{base}/api/talk"))
                .json(&json!({ "peer": peer }))
                .send()
                .await
        }
        CtlCmd::Bring { peer, expect } => {
            client
                .post(format!("{base}/api/bring"))
                .json(&json!({ "peer": peer, "expected": expect }))
                .send()
                .await
        }
        CtlCmd::Sit { name } => {
            client
                .post(format!("{base}/api/sit"))
                .json(&json!({ "name": name }))
                .send()
                .await
        }
        CtlCmd::Word { circle } => {
            let url = match circle {
                Some(cid) => format!("{base}/api/word?circle_id={cid}"),
                None => format!("{base}/api/word"),
            };
            client.get(url).send().await
        }
        CtlCmd::File { path, peer } => {
            client
                .post(format!("{base}/api/file"))
                .json(&json!({ "path": path, "peer": peer }))
                .send()
                .await
        }
        CtlCmd::Yes { call, peer } => {
            client
                .post(format!("{base}/api/yes"))
                .json(&json!({ "call_id": call, "peer": peer }))
                .send()
                .await
        }
        CtlCmd::No { call, peer } => {
            client
                .post(format!("{base}/api/no"))
                .json(&json!({ "call_id": call, "peer": peer }))
                .send()
                .await
        }
        CtlCmd::Receive { policy, call, peer } => {
            let scope = if call { "call" } else { "file" };
            client
                .post(format!("{base}/api/receive"))
                .json(&json!({ "scope": scope, "policy": policy, "peer": peer }))
                .send()
                .await
        }
        CtlCmd::Bye { peer, circle } => {
            client
                .post(format!("{base}/api/bye"))
                .json(&json!({ "peer": peer, "circle_id": circle }))
                .send()
                .await
        }
    }
    .map_err(|e| format!("Failed to reach citizen at {base}: {e}"))?;

    let status = resp.status();
    let body: Value = resp
        .json()
        .await
        .map_err(|e| format!("Invalid JSON response: {e}"))?;

    println!(
        "{}",
        serde_json::to_string_pretty(&body).unwrap_or_else(|_| body.to_string())
    );

    if !status.is_success() || body.get("ok").and_then(|v| v.as_bool()) == Some(false) {
        return Err(body
            .get("error")
            .and_then(|v| v.as_str())
            .unwrap_or("Command failed")
            .to_string());
    }
    Ok(())
}
