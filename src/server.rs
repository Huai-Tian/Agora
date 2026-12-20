use std::path::PathBuf;

use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{DefaultBodyLimit, Multipart, Query, State};
use axum::http::StatusCode;
use axum::response::{Html, IntoResponse, Json};
use axum::routing::{get, post};
use axum::Router;
use futures_util::{SinkExt, StreamExt};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::citizen::{Citizen, opt_u64_str};

const INDEX_HTML: &str = include_str!("../web/index.html");

pub fn build_router(citizen: Citizen) -> Router {
    Router::new()
        .route("/", get(index_handler))
        .route("/ws", get(ws_handler))
        .route("/api/status", get(api_status))
        .route("/api/inbox", get(api_inbox))
        .route("/api/recent", get(api_recent))
        .route("/api/wait", get(api_wait))
        .route("/api/ring", get(api_ring))
        .route("/api/dial", post(api_dial))
        .route("/api/await_secret", post(api_await_secret))
        .route("/api/meet", post(api_meet))
        .route("/api/circle", post(api_circle))
        .route("/api/gsay", post(api_gsay))
        .route("/api/say", post(api_say))
        .route("/api/talk", post(api_talk))
        .route("/api/bring", post(api_bring))
        .route("/api/sit", post(api_sit))
        .route("/api/word", get(api_word))
        .route("/api/file", post(api_file))
        .route(
            "/api/file/upload",
            post(api_file_upload).layer(DefaultBodyLimit::max(256 * 1024 * 1024)),
        )
        .route("/api/yes", post(api_yes))
        .route("/api/no", post(api_no))
        .route("/api/receive", post(api_receive))
        .route("/api/bye", post(api_bye))
        .with_state(citizen)
}

async fn index_handler() -> Html<&'static str> {
    Html(INDEX_HTML)
}

async fn ws_handler(ws: WebSocketUpgrade, State(citizen): State<Citizen>) -> impl IntoResponse {
    ws.on_upgrade(move |socket| handle_ws(socket, citizen))
}

async fn handle_ws(socket: WebSocket, citizen: Citizen) {
    let (mut sender, mut receiver) = socket.split();
    let mut rx = citizen.subscribe();

    let init_payload = json!({
        "type": "init",
        "status": citizen.status().await,
        "feed": citizen.recent_feed().await,
    });
    if sender
        .send(Message::Text(init_payload.to_string().into()))
        .await
        .is_err()
    {
        return;
    }

    let send_task = tokio::spawn(async move {
        loop {
            match rx.recv().await {
                Ok(envelope) => {
                    let msg = json!({
                        "type": "event",
                        "envelope": envelope,
                        "status": citizen.status().await,
                    });
                    if sender
                        .send(Message::Text(msg.to_string().into()))
                        .await
                        .is_err()
                    {
                        break;
                    }
                }
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                    let msg = json!({
                        "type": "sync",
                        "status": citizen.status().await,
                    });
                    if sender
                        .send(Message::Text(msg.to_string().into()))
                        .await
                        .is_err()
                    {
                        break;
                    }
                }
                Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
            }
        }
    });

    while let Some(Ok(msg)) = receiver.next().await {
        if matches!(msg, Message::Close(_)) {
            break;
        }
    }
    send_task.abort();
}

fn ok_json(v: Value) -> (StatusCode, Json<Value>) {
    (StatusCode::OK, Json(v))
}

fn err_json(msg: String) -> (StatusCode, Json<Value>) {
    (StatusCode::BAD_REQUEST, Json(json!({ "ok": false, "error": msg })))
}

async fn api_status(State(citizen): State<Citizen>) -> impl IntoResponse {
    ok_json(json!({ "ok": true, "status": citizen.status().await }))
}

async fn api_inbox(State(citizen): State<Citizen>) -> impl IntoResponse {
    let events = citizen.drain_inbox().await;
    ok_json(json!({ "ok": true, "events": events }))
}

#[derive(Deserialize)]
struct RecentQuery {
    channel: Option<String>,
    limit: Option<usize>,
    after_seq: Option<u64>,
}

async fn api_recent(
    State(citizen): State<Citizen>,
    Query(q): Query<RecentQuery>,
) -> impl IntoResponse {
    let (events, unread_count) = citizen
        .recent(q.channel.as_deref(), q.limit.unwrap_or(30), q.after_seq)
        .await;
    ok_json(json!({
        "ok": true,
        "events": events,
        "unread_count": unread_count
    }))
}

#[derive(Deserialize)]
struct WaitQuery {
    timeout: Option<u64>,
}

async fn api_wait(
    State(citizen): State<Citizen>,
    Query(q): Query<WaitQuery>,
) -> impl IntoResponse {
    let (events, timed_out) = citizen.wait_inbox(q.timeout.unwrap_or(30)).await;
    ok_json(json!({ "ok": true, "events": events, "timed_out": timed_out }))
}

#[derive(Deserialize)]
struct RingQuery {
    after_seq: Option<u64>,
    timeout: Option<u64>,
}

async fn api_ring(
    State(citizen): State<Citizen>,
    Query(q): Query<RingQuery>,
) -> impl IntoResponse {
    let (ring, latest_seq, unread_count) = citizen
        .ring_watch(q.after_seq.unwrap_or(0), q.timeout.unwrap_or(60))
        .await;
    ok_json(json!({
        "ok": true,
        "ring": ring,
        "latest_seq": latest_seq,
        "unread_count": unread_count,
    }))
}

#[derive(Deserialize)]
struct DialReq {
    addr: String,
    secret: Option<String>,
}

async fn api_dial(
    State(citizen): State<Citizen>,
    Json(req): Json<DialReq>,
) -> impl IntoResponse {
    match citizen.dial(&req.addr, req.secret.as_deref()).await {
        Ok(id) => ok_json(json!({ "ok": true, "id": id, "status": citizen.status().await })),
        Err(e) => err_json(e),
    }
}

#[derive(Deserialize)]
struct SecretReq {
    secret: String,
}

async fn api_await_secret(
    State(citizen): State<Citizen>,
    Json(req): Json<SecretReq>,
) -> impl IntoResponse {
    citizen.await_secret(&req.secret).await;
    ok_json(json!({ "ok": true }))
}

#[derive(Deserialize)]
struct MeetReq {
    teahouse: String,
    room: String,
    secret: Option<String>,
}

async fn api_meet(
    State(citizen): State<Citizen>,
    Json(req): Json<MeetReq>,
) -> impl IntoResponse {
    match citizen
        .meet(&req.teahouse, &req.room, req.secret.as_deref())
        .await
    {
        Ok(id) => ok_json(json!({ "ok": true, "id": id, "status": citizen.status().await })),
        Err(e) => err_json(e),
    }
}

#[derive(Deserialize)]
struct CircleReq {
    #[serde(default)]
    members: Vec<String>,
    seats: Option<String>,
}

async fn api_circle(
    State(citizen): State<Citizen>,
    Json(req): Json<CircleReq>,
) -> impl IntoResponse {
    match citizen.form_circle(req.members, req.seats.as_deref()).await {
        Ok(invited) => ok_json(json!({ "ok": true, "invited": invited, "status": citizen.status().await })),
        Err(e) => err_json(e),
    }
}

#[derive(Deserialize)]
struct GsayReq {
    text: String,
    #[serde(default, with = "opt_u64_str")]
    circle_id: Option<u64>,
}

async fn api_gsay(
    State(citizen): State<Citizen>,
    Json(req): Json<GsayReq>,
) -> impl IntoResponse {
    match citizen.circle_speak(&req.text, req.circle_id).await {
        Ok(()) => ok_json(json!({ "ok": true })),
        Err(e) => err_json(e),
    }
}

#[derive(Deserialize)]
struct SayReq {
    text: String,
    peer: Option<String>,
}

async fn api_say(
    State(citizen): State<Citizen>,
    Json(req): Json<SayReq>,
) -> impl IntoResponse {
    match citizen.direct_speak(&req.text, req.peer.as_deref()).await {
        Ok(()) => ok_json(json!({ "ok": true })),
        Err(e) => err_json(e),
    }
}

#[derive(Deserialize)]
struct TalkReq {
    peer: String,
}

async fn api_talk(
    State(citizen): State<Citizen>,
    Json(req): Json<TalkReq>,
) -> impl IntoResponse {
    match citizen.focus_peer(&req.peer).await {
        Ok((id, name)) => {
            ok_json(json!({ "ok": true, "id": id, "name": name, "status": citizen.status().await }))
        }
        Err(e) => err_json(e),
    }
}

#[derive(Deserialize)]
struct BringReq {
    peer: Option<String>,
    expected: Option<String>,
}

async fn api_bring(
    State(citizen): State<Citizen>,
    Json(req): Json<BringReq>,
) -> impl IntoResponse {
    match citizen
        .bring(req.peer.as_deref(), req.expected.as_deref())
        .await
    {
        Ok(n) => ok_json(json!({ "ok": true, "table_size": n })),
        Err(e) => err_json(e),
    }
}

#[derive(Deserialize)]
struct SitReq {
    name: Option<String>,
}

async fn api_sit(
    State(citizen): State<Citizen>,
    Json(req): Json<SitReq>,
) -> impl IntoResponse {
    match citizen.sit(req.name.as_deref()).await {
        Ok(()) => ok_json(json!({ "ok": true, "status": citizen.status().await })),
        Err(e) => err_json(e),
    }
}

#[derive(Deserialize)]
struct WordQuery {
    circle_id: Option<String>,
}

async fn api_word(
    State(citizen): State<Citizen>,
    Query(q): Query<WordQuery>,
) -> impl IntoResponse {
    let cid = match q.circle_id.as_deref().map(str::trim) {
        None | Some("") => None,
        Some(s) => match s.parse::<u64>() {
            Ok(v) => Some(v),
            Err(_) => return err_json(format!("Invalid circle_id: '{s}'")),
        },
    };
    match citizen.sas_word(cid).await {
        Ok(report) => ok_json(json!({ "ok": true, "word": report })),
        Err(e) => err_json(e),
    }
}

#[derive(Deserialize)]
struct FilePathReq {
    path: String,
    peer: Option<String>,
}

async fn api_file(
    State(citizen): State<Citizen>,
    Json(req): Json<FilePathReq>,
) -> impl IntoResponse {
    let path = PathBuf::from(&req.path);
    match citizen.send_file_path(&path, req.peer.as_deref()).await {
        Ok(name) => ok_json(json!({ "ok": true, "name": name })),
        Err(e) => err_json(e),
    }
}

async fn api_file_upload(
    State(citizen): State<Citizen>,
    mut multipart: Multipart,
) -> impl IntoResponse {
    let mut peer: Option<String> = None;
    let mut filename: Option<String> = None;
    let mut bytes: Option<Vec<u8>> = None;

    while let Ok(Some(field)) = multipart.next_field().await {
        let field_name = field.name().unwrap_or("").to_string();
        if field_name == "peer" {
            if let Ok(text) = field.text().await
                && !text.trim().is_empty()
            {
                peer = Some(text.trim().to_string());
            }
        } else if field_name == "file" {
            filename = field.file_name().map(|s| s.to_string());
            match field.bytes().await {
                Ok(b) => bytes = Some(b.to_vec()),
                Err(e) => return err_json(format!("Upload read failed: {e}")),
            }
        }
    }

    let Some(data) = bytes else {
        return err_json("Missing 'file' field".to_string());
    };
    let name = filename.unwrap_or_else(|| "upload.bin".to_string());

    match citizen.send_file_bytes(name, data, peer.as_deref()).await {
        Ok(sent_name) => ok_json(json!({ "ok": true, "name": sent_name })),
        Err(e) => err_json(e),
    }
}

#[derive(Deserialize, Default)]
struct ConsentReq {
    call_id: Option<u64>,
    peer: Option<String>,
}

async fn api_yes(
    State(citizen): State<Citizen>,
    Json(req): Json<ConsentReq>,
) -> impl IntoResponse {
    match citizen.yes_unified(req.call_id, req.peer.as_deref()).await {
        Ok((kind, name)) => ok_json(json!({
            "ok": true,
            "kind": kind,
            "name": name,
            "status": citizen.status().await
        })),
        Err(e) => err_json(e),
    }
}

async fn api_no(
    State(citizen): State<Citizen>,
    Json(req): Json<ConsentReq>,
) -> impl IntoResponse {
    match citizen.no_unified(req.call_id, req.peer.as_deref()).await {
        Ok((kind, detail)) => ok_json(json!({
            "ok": true,
            "kind": kind,
            "detail": detail,
            "status": citizen.status().await
        })),
        Err(e) => err_json(e),
    }
}

#[derive(Deserialize)]
struct ReceiveReq {
    policy: String,
    scope: Option<String>,
    peer: Option<String>,
}

async fn api_receive(
    State(citizen): State<Citizen>,
    Json(req): Json<ReceiveReq>,
) -> impl IntoResponse {
    match citizen
        .set_receive_scope(req.scope.as_deref(), &req.policy, req.peer.as_deref())
        .await
    {
        Ok(()) => ok_json(json!({ "ok": true, "status": citizen.status().await })),
        Err(e) => err_json(e),
    }
}

#[derive(Deserialize, Default)]
struct ByeReq {
    peer: Option<String>,
    #[serde(default, with = "opt_u64_str")]
    circle_id: Option<u64>,
}

async fn api_bye(
    State(citizen): State<Citizen>,
    Json(req): Json<ByeReq>,
) -> impl IntoResponse {
    if let Some(cid) = req.circle_id {
        return match citizen.leave_circle(cid).await {
            Ok(()) => ok_json(json!({
                "ok": true,
                "kind": "circle",
                "circle_id": cid.to_string(),
                "status": citizen.status().await
            })),
            Err(e) => err_json(e),
        };
    }
    match citizen.bye(req.peer.as_deref()).await {
        Ok(who) => ok_json(json!({
            "ok": true,
            "kind": "peer",
            "who": who,
            "status": citizen.status().await
        })),
        Err(e) => err_json(e),
    }
}
