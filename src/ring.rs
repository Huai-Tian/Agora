use std::time::Duration;

use serde_json::Value;

pub struct RingConfig {
    pub api_base: String,
    pub exec: Option<String>,
    pub coalesce_secs: u64,
    pub timeout_secs: u64,
    pub bell: bool,
    pub once: bool,
}

pub async fn run_ring(cfg: RingConfig) -> Result<(), String> {
    let base = cfg.api_base.trim_end_matches('/').to_string();
    let client = reqwest::Client::builder()
        .no_proxy()
        .build()
        .map_err(|e| format!("HTTP client error: {e}"))?;

    eprintln!("[Agora Ring] Listening on {base} (read-only; never consumes inbox)");
    if let Some(cmd) = &cfg.exec {
        eprintln!("[Agora Ring] Wake-up command: {cmd}");
    }

    let mut last_rung_seq: u64 = 0;

    loop {
        let url = format!(
            "{base}/api/ring?after_seq={last_rung_seq}&timeout={}",
            cfg.timeout_secs.clamp(1, 300)
        );
        let resp = match client.get(&url).send().await {
            Ok(r) => r,
            Err(e) => {
                eprintln!("[Agora Ring] Citizen unreachable ({e}); retrying in 2s...");
                tokio::time::sleep(Duration::from_secs(2)).await;
                continue;
            }
        };

        let body: Value = match resp.json().await {
            Ok(v) => v,
            Err(e) => {
                eprintln!("[Agora Ring] Invalid JSON ({e}); retrying in 2s...");
                tokio::time::sleep(Duration::from_secs(2)).await;
                continue;
            }
        };

        let rang = body.get("ring").and_then(|v| v.as_bool()).unwrap_or(false);
        if !rang {
            continue;
        }

        // Coalesce rapid message bursts into a single clean ring.
        if cfg.coalesce_secs > 0 {
            tokio::time::sleep(Duration::from_secs(cfg.coalesce_secs)).await;
            if let Ok(r2) = client
                .get(format!("{base}/api/ring?after_seq={last_rung_seq}&timeout=1"))
                .send()
                .await
                && let Ok(v2) = r2.json::<Value>().await
                && let Some(seq) = v2.get("latest_seq").and_then(|v| v.as_u64())
                && seq > last_rung_seq
            {
                last_rung_seq = seq;
                let unread = v2.get("unread_count").and_then(|v| v.as_u64()).unwrap_or(1);
                fire_ring(&base, last_rung_seq, unread, cfg.bell, cfg.exec.as_deref()).await;
                if cfg.once {
                    return Ok(());
                }
                continue;
            }
        }

        let latest_seq = body.get("latest_seq").and_then(|v| v.as_u64()).unwrap_or(0);
        let unread = body.get("unread_count").and_then(|v| v.as_u64()).unwrap_or(1);
        if latest_seq > last_rung_seq {
            last_rung_seq = latest_seq;
            fire_ring(&base, last_rung_seq, unread, cfg.bell, cfg.exec.as_deref()).await;
            if cfg.once {
                return Ok(());
            }
        }
    }
}

async fn fire_ring(
    api_base: &str,
    latest_seq: u64,
    unread_count: u64,
    bell: bool,
    exec: Option<&str>,
) {
    if bell {
        eprint!("\x07");
    }
    eprintln!(
        "[Agora Ring] RING! {unread_count} unread event(s) up to seq #{latest_seq} at {api_base}"
    );

    if let Some(cmd_str) = exec {
        let mut command = build_shell_command(cmd_str);
        command
            .env("AGORA_API", api_base)
            .env("AGORA_LATEST_SEQ", latest_seq.to_string())
            .env("AGORA_UNREAD_COUNT", unread_count.to_string());

        match command.status().await {
            Ok(status) => {
                if !status.success() {
                    eprintln!("[Agora Ring] Wake-up command exited with {status}");
                }
            }
            Err(e) => {
                eprintln!("[Agora Ring] Failed to spawn wake-up command: {e}");
            }
        }
    }
}

fn build_shell_command(cmd_str: &str) -> tokio::process::Command {
    #[cfg(target_os = "windows")]
    {
        let mut c = tokio::process::Command::new("cmd");
        c.args(["/C", cmd_str]);
        c
    }
    #[cfg(not(target_os = "windows"))]
    {
        let mut c = tokio::process::Command::new("sh");
        c.args(["-c", cmd_str]);
        c
    }
}
