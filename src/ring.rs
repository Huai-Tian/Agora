use std::time::Duration;

use serde_json::Value;

pub struct RingConfig {
    pub api_base: String,
    pub exec: Option<String>,
    pub coalesce_secs: u64,
    pub mentions_only: bool,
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
        let mut batch = match watch(
            &client,
            &base,
            last_rung_seq,
            cfg.timeout_secs,
            cfg.mentions_only,
        )
        .await
        {
            Ok(Some(result)) => result,
            Ok(None) => continue,
            Err(e) => {
                eprintln!("[Agora Ring] {e}; retrying in 2s...");
                tokio::time::sleep(Duration::from_secs(2)).await;
                continue;
            }
        };
        if cfg.coalesce_secs > 0 {
            tokio::time::sleep(Duration::from_secs(cfg.coalesce_secs)).await;
            // A reader may already have consumed this burst. Never use a stale ring.
            match watch(&client, &base, last_rung_seq, 1, cfg.mentions_only).await {
                Ok(Some(result)) => batch = result,
                Ok(None) => continue,
                Err(e) => {
                    eprintln!("[Agora Ring] {e}");
                    continue;
                }
            }
        }
        let (latest_seq, unread) = batch;
        let result = fire_ring(&base, latest_seq, unread, cfg.bell, cfg.exec.as_deref()).await;
        if cfg.once {
            return result;
        }
        if let Err(error) = result {
            eprintln!("[Agora Ring] {error}. Still watching for new events.");
        }
        last_rung_seq = latest_seq;
    }
}

async fn watch(
    client: &reqwest::Client,
    base: &str,
    after: u64,
    timeout: u64,
    mentions_only: bool,
) -> Result<Option<(u64, u64)>, String> {
    let url = format!(
        "{base}/api/ring?after_seq={after}&timeout={}&mentions_only={mentions_only}",
        timeout.clamp(1, 300)
    );
    let body: Value = client
        .get(url)
        .send()
        .await
        .and_then(|r| r.error_for_status())
        .map_err(|e| e.to_string())?
        .json()
        .await
        .map_err(|e| e.to_string())?;
    if mentions_only && body["mentions_only"] != true {
        return Err("The server does not support --mentions-only. Update agora serve".into());
    }
    match (
        body["ring"].as_bool(),
        body["latest_seq"].as_u64(),
        body["unread_count"].as_u64(),
    ) {
        (Some(false), _, _) => Ok(None),
        (Some(true), Some(seq), Some(count)) if seq > after && count > 0 => Ok(Some((seq, count))),
        _ => Err("Invalid ring response".into()),
    }
}

async fn fire_ring(
    api_base: &str,
    latest_seq: u64,
    unread_count: u64,
    bell: bool,
    exec: Option<&str>,
) -> Result<(), String> {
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

        let status = command
            .status()
            .await
            .map_err(|e| format!("Failed to spawn wake-up command: {e}"))?;
        if !status.success() {
            // The command may have partially run. Do not automatically replay it.
            return Err(format!("Wake-up command exited with {status}"));
        }
    }
    Ok(())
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
