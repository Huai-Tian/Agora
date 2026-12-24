use clap::Subcommand;
use serde_json::{Value, json};

use crate::citizen::ReadOptions;

#[derive(clap::Args, Debug)]
pub struct InboxArgs {
    /// Only read speech containing @your-name and all non-speech events
    #[arg(long)]
    mentions_only: bool,
    /// Take at most this many matching events, leaving the rest unread
    #[arg(long, short)]
    limit: Option<std::num::NonZeroUsize>,
}

impl InboxArgs {
    fn request(
        self,
        client: &reqwest::Client,
        base: &str,
        timeout: Option<u64>,
    ) -> reqwest::RequestBuilder {
        let options = ReadOptions {
            timeout,
            mentions_only: self.mentions_only,
            limit: self.limit,
        };
        client
            .get(format!("{base}/api/{}", options.path()))
            .query(&options)
    }
}

#[derive(Subcommand, Debug)]
pub enum CtlCmd {
    /// Show own citizen identity, peers, circles, and pending offers
    Status,
    /// Read matching unread events (all by default)
    Inbox(InboxArgs),
    /// Read recent in-memory session events without consuming inbox or changing unread_count
    Recent {
        /// Optional channel (heard, line:1 for incoming and outgoing, dm:1, circle:<id>, system)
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
        #[command(flatten)]
        read: InboxArgs,
    },
    /// Connect to another citizen's e2ee address
    Dial {
        addr: String,
        #[arg(short, long)]
        secret: Option<String>,
    },
    /// Prepare a passphrase gate for incoming connections (one-time by default, or --stable)
    AwaitSecret {
        secret: String,
        /// Keep the gate active for every incoming connection (use a high-entropy machine secret)
        #[arg(long, default_value_t = false)]
        stable: bool,
    },
    /// Meet via a teahouse (relay) room
    Meet {
        teahouse: String,
        room: String,
        #[arg(short, long)]
        secret: Option<String>,
    },
    /// Direct UDP hole-punch via an introducer (same-port UDP of `agora teahouse`; fails loudly)
    Punch {
        introducer: String,
        tag: String,
        #[arg(short, long)]
        secret: Option<String>,
    },
    /// Form a circle (group table) or a selective private sub-circle
    Circle {
        /// Optional names. Omitting names without --solo replaces your tables with a roll call.
        members: Vec<String>,
        /// Start alone, keeping all existing tables and direct lines.
        #[arg(long, conflicts_with = "members")]
        solo: bool,
        /// Seat mode override: open | closed
        #[arg(long)]
        seats: Option<String>,
    },
    /// Speak in a circle (group table)
    Gsay {
        text: String,
        #[arg(short, long)]
        circle: u64,
    },
    /// Speak 1:1 privately with a peer
    Say {
        text: String,
        #[arg(short, long)]
        peer: String,
    },
    /// Offer a seat in the current circle to a peer
    Bring {
        #[arg(short, long)]
        peer: String,
        #[arg(short, long)]
        expect: Option<String>,
    },
    /// Accept a pending seat offer
    Sit {
        #[arg(short, long)]
        name: Option<String>,
        #[arg(long)]
        offer_id: Option<u64>,
    },
    /// Display 12-digit SAS verification word(s)
    Word {
        #[arg(short, long)]
        circle: Option<u64>,
        #[arg(short, long, conflicts_with = "circle")]
        peer: Option<String>,
    },
    /// Offer and stream a local file to a peer
    File {
        path: String,
        #[arg(short, long)]
        peer: String,
    },
    /// Accept an offered file by request ID or line
    Yes {
        #[arg(short, long)]
        request_id: Option<u64>,
        #[arg(short, long)]
        peer: Option<String>,
    },
    /// Decline a request or stop a file on the named line
    No {
        #[arg(short, long)]
        request_id: Option<u64>,
        #[arg(short, long)]
        peer: Option<String>,
    },
    /// Set the file policy of a direct line
    Receive {
        policy: String,
        #[arg(short, long)]
        peer: String,
    },
    /// Leave all circles and close one direct line
    Bye {
        #[arg(short, long)]
        peer: String,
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
        CtlCmd::Inbox(read) => read.request(&client, base, None).send().await,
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
        CtlCmd::Wait { timeout, read } => read.request(&client, base, Some(timeout)).send().await,
        CtlCmd::Dial { addr, secret } => {
            client
                .post(format!("{base}/api/dial"))
                .json(&json!({ "addr": addr, "secret": secret }))
                .send()
                .await
        }
        CtlCmd::AwaitSecret { secret, stable } => {
            client
                .post(format!("{base}/api/await_secret"))
                .json(&json!({ "secret": secret, "stable": stable }))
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
        CtlCmd::Punch {
            introducer,
            tag,
            secret,
        } => {
            client
                .post(format!("{base}/api/punch"))
                .json(&json!({ "introducer": introducer, "tag": tag, "secret": secret }))
                .send()
                .await
        }
        CtlCmd::Circle {
            members,
            seats,
            solo,
        } => {
            client
                .post(format!("{base}/api/circle"))
                .json(&json!({ "members": members, "seats": seats, "solo": solo }))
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
        CtlCmd::Bring { peer, expect } => {
            client
                .post(format!("{base}/api/bring"))
                .json(&json!({ "peer": peer, "expected": expect }))
                .send()
                .await
        }
        CtlCmd::Sit { name, offer_id } => {
            client
                .post(format!("{base}/api/sit"))
                .json(&json!({ "name": name, "offer_id": offer_id }))
                .send()
                .await
        }
        CtlCmd::Word { circle, peer } => {
            client
                .get(format!("{base}/api/word"))
                .query(&[("circle_id", circle.map(|c| c.to_string())), ("peer", peer)])
                .send()
                .await
        }
        CtlCmd::File { path, peer } => {
            client
                .post(format!("{base}/api/file"))
                .json(&json!({ "path": path, "peer": peer }))
                .send()
                .await
        }
        CtlCmd::Yes { request_id, peer } => {
            client
                .post(format!("{base}/api/yes"))
                .json(&json!({ "request_id": request_id, "peer": peer }))
                .send()
                .await
        }
        CtlCmd::No { request_id, peer } => {
            client
                .post(format!("{base}/api/no"))
                .json(&json!({ "request_id": request_id, "peer": peer }))
                .send()
                .await
        }
        CtlCmd::Receive { policy, peer } => {
            client
                .post(format!("{base}/api/receive"))
                .json(&json!({ "policy": policy, "peer": peer }))
                .send()
                .await
        }
        CtlCmd::Bye { peer } => {
            client
                .post(format!("{base}/api/bye"))
                .json(&json!({ "peer": peer }))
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
