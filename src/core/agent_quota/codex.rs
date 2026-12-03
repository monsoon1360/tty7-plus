//! Let the official Codex client own browser login, credential storage and renewal.
use super::{Balance, Provider};
use crate::ui::i18n::L10nKey;
use serde_json::{Value, json};
use smol::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    process::{Child, ChildStdin, ChildStdout, Command, Stdio},
};
use std::path::PathBuf;

fn private_home() -> Result<PathBuf, L10nKey> {
    Ok(crate::core::config::config_dir_path()
        .ok_or(L10nKey::SettingsAiConfigDirError)?
        .join("quota-codex"))
}

pub(super) struct Client {
    _child: Child,
    input: ChildStdin,
    output: BufReader<ChildStdout>,
}

impl Client {
    async fn start(home: Option<PathBuf>) -> Result<Self, L10nKey> {
        let mut cmd = Command::new("codex");
        if let Some(home) = home {
            cmd.env("CODEX_HOME", home);
        }
        let mut child = cmd
            .arg("app-server")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .map_err(|e| {
                if e.kind() == std::io::ErrorKind::NotFound {
                    L10nKey::QuotaCodexMissing
                } else {
                    L10nKey::QuotaNoData
                }
            })?;
        let mut client = Self {
            input: child.stdin.take().unwrap(),
            output: BufReader::new(child.stdout.take().unwrap()),
            _child: child,
        };
        client.call(1,"initialize", json!({"clientInfo":{"name":"tty7","version":env!("CARGO_PKG_VERSION")},"capabilities":{}})).await?;
        client.send(json!({"method":"initialized"})).await?;
        Ok(client)
    }

    async fn send(&mut self, value: Value) -> Result<(), L10nKey> {
        let mut bytes = value.to_string().into_bytes();
        bytes.push(b'\n');
        self.input
            .write_all(&bytes)
            .await
            .map_err(|_| L10nKey::QuotaNoData)
    }

    async fn next(&mut self) -> Result<Value, L10nKey> {
        const MAX: u64 = 1024 * 1024;
        let mut line = Vec::new();
        (&mut self.output)
            .take(MAX)
            .read_until(b'\n', &mut line)
            .await
            .map_err(|_| L10nKey::QuotaNoData)?;
        if line.last() != Some(&b'\n') {
            return Err(L10nKey::QuotaNoData);
        }
        serde_json::from_slice(&line).map_err(|_| L10nKey::QuotaNoData)
    }

    async fn call(&mut self, id: u32, method: &str, params: Value) -> Result<Value, L10nKey> {
        self.send(json!({"id":id,"method":method,"params":params}))
            .await?;
        loop {
            let msg = self.next().await?;
            if msg["id"] == id {
                return msg.get("result").cloned().ok_or(L10nKey::QuotaNoData);
            }
        }
    }
}

pub(super) struct Login {
    client: Client,
    id: String,
}
impl Login {
    pub(super) async fn begin() -> Result<(String, Self), L10nKey> {
        let home = private_home()?;
        smol::fs::create_dir_all(&home)
            .await
            .map_err(|_| L10nKey::SettingsAiConfigDirError)?;
        let mut client = Client::start(Some(home)).await?;
        let started = client
            .call(2, "account/login/start", json!({"type":"chatgpt"}))
            .await?;
        let url = started["authUrl"]
            .as_str()
            .ok_or(L10nKey::QuotaNoData)?
            .to_owned();
        let id = started["loginId"]
            .as_str()
            .ok_or(L10nKey::QuotaNoData)?
            .to_owned();
        Ok((url, Self { client, id }))
    }
    pub(super) async fn finish(mut self) -> Result<(), L10nKey> {
        loop {
            let msg = self.client.next().await?;
            if msg["method"] == "account/login/completed" && msg["params"]["loginId"] == self.id {
                return if msg["params"]["success"] == true {
                    Ok(())
                } else {
                    Err(L10nKey::QuotaRejected)
                };
            }
        }
    }
}

async fn read(home: Option<PathBuf>) -> Result<Balance, L10nKey> {
    let mut client = Client::start(home).await?;
    let account = client.call(2, "account/read", json!({})).await?;
    if account["account"].is_null() || account["account"]["type"] == "apiKey" {
        return Err(L10nKey::QuotaLoginNeeded);
    }
    let result = client
        .call(3, "account/rateLimits/read", Value::Null)
        .await?;
    rpc_balance(&result).ok_or(L10nKey::QuotaNoData)
}

fn rpc_balance(result: &Value) -> Option<Balance> {
    fn windows(bucket: &Value) -> Option<Balance> {
        let window = |w: &Value| {
            json!({
                "used_percent":w["usedPercent"],
                "limit_window_seconds":w["windowDurationMins"].as_u64().and_then(|minutes|minutes.checked_mul(60)),
                "reset_at":w["resetsAt"]
            })
        };
        Provider::Codex.balance(&json!({"rate_limit":{
            "primary_window":window(&bucket["primary"]),
            "secondary_window":window(&bucket["secondary"])
        }}))
    }
    let buckets = result["rateLimitsByLimitId"].as_object();
    let primary = buckets
        .and_then(|map| map.get("codex"))
        .unwrap_or(&result["rateLimits"]);
    let mut rows = windows(primary).unwrap_or_default();
    if let Some(buckets) = buckets {
        for (id, bucket) in buckets {
            if id == "codex" || primary["limitId"].as_str() == Some(id.as_str()) {
                continue;
            }
            if let Some(mut other) = windows(bucket) {
                let name = bucket["limitName"].as_str().unwrap_or(id);
                for row in &mut other {
                    row.pool = Some(name.to_owned());
                }
                rows.extend(other);
            }
        }
    }
    (!rows.is_empty()).then_some(rows)
}

pub(super) async fn balance() -> Result<Balance, L10nKey> {
    let home = private_home()?;
    if smol::fs::metadata(&home).await.is_ok() {
        match read(Some(home)).await {
            Err(L10nKey::QuotaLoginNeeded) => {}
            other => return other,
        }
    }
    read(None).await
}

pub(super) async fn disconnect() -> Result<(), L10nKey> {
    let home = private_home()?;
    if smol::fs::metadata(&home).await.is_ok() {
        Client::start(Some(home))
            .await?
            .call(2, "account/logout", Value::Null)
            .await?;
    }
    Ok(())
}
