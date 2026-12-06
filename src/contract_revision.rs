//! MCP reply-contract revisions (`contract_revision`): a caller pins a published revision per
//! call (`params.arguments.contract_revision`), per HTTP request (`X-Joppa-Contract-Revision`),
//! or per session at `initialize` (`params.contract_revision`, echoed via `mcp-session-id` and
//! persisted per bearer credential). Without a pin, Joppa serves `LATEST`. At least the last
//! `WINDOW` revisions stay supported. Older numbers return an explicit error naming `MIN`.
use anyhow::{Context, Result, bail};
use deadpool_postgres::Pool;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::{LazyLock, Mutex};
use uuid::Uuid;

/// HTTP header that pins the reply-contract revision of one MCP request.
pub const HEADER: &str = "x-joppa-contract-revision";

/// Standard MCP Streamable HTTP session header returned by `initialize`.
pub const SESSION_HEADER: &str = "mcp-session-id";

/// The latest published MCP reply-contract revision (`1` = legacy card, `2` = minimum object).
pub const LATEST: u32 = 2;

/// Number of published reply-contract revisions retained concurrently.
pub const WINDOW: u32 = 10;

/// Oldest supported reply-contract revision for `LATEST`.
pub const MIN: u32 = min_supported(LATEST);

/// Optional runtime env var overriding the unpinned default contract revision (`1..=LATEST`).
pub const DEFAULT_ENV: &str = "JOPPA_DEFAULT_CONTRACT_REVISION";

/// Active default revision when a call and its session omit `contract_revision`.
pub fn default_revision() -> u32 {
    std::env::var(DEFAULT_ENV)
        .ok()
        .and_then(|s| s.trim().parse::<i64>().ok())
        .and_then(|n| validate(n).ok())
        .unwrap_or(LATEST)
}

const SESSION_CAP: usize = 4096;

static SESSIONS: LazyLock<Mutex<HashMap<String, Option<i64>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

tokio::task_local! {
    static REVISION: u32;
}

/// Oldest supported contract revision for `latest` and the 10-revision window.
pub const fn min_supported(latest: u32) -> u32 {
    let floor = latest.saturating_sub(WINDOW - 1);
    if floor == 0 { 1 } else { floor }
}

/// Validate `n` against `[min_supported(latest)..=latest]`.
pub fn validate_for(n: i64, latest: u32) -> Result<u32> {
    let min = min_supported(latest);
    if n >= 1 && (n as u64) < u64::from(min) {
        bail!(
            "unsupported contract_revision {n}: oldest supported contract_revision is {min} (latest is {latest})"
        );
    }
    if n < 1 || (n as u64) > u64::from(latest) {
        bail!("unsupported contract_revision {n}: supported range is {min} to {latest}");
    }
    Ok(n as u32)
}

/// Validate `n` against `[MIN..=LATEST]`.
pub fn validate(n: i64) -> Result<u32> {
    validate_for(n, LATEST)
}

fn parse_value(v: &Value) -> Result<u32> {
    let n = v.as_i64().context("contract_revision must be an integer")?;
    validate(n)
}

fn parse_session_id(raw: &str) -> Result<Option<u32>> {
    let Some((rev, _)) = raw
        .trim()
        .strip_prefix("jps1-")
        .and_then(|s| s.split_once('-'))
    else {
        return Ok(None);
    };
    let n: i64 = rev
        .parse()
        .context("contract_revision must be an integer")?;
    Ok(Some(validate(n)?))
}

fn cache_put(key: &str, value: Option<i64>) {
    let mut map = SESSIONS.lock().unwrap_or_else(|e| e.into_inner());
    if map.len() >= SESSION_CAP && !map.contains_key(key) {
        map.clear();
    }
    map.insert(key.to_owned(), value);
}

/// Record or clear the session pin from `initialize` `params` and return `(active, info, session_id)`.
pub async fn initialize(
    pool: &Pool,
    session_key: Option<&str>,
    params: &Value,
) -> Result<(u32, Value, String)> {
    let pinned = match params.get("contract_revision") {
        None | Some(Value::Null) => None,
        Some(v) => Some(parse_value(v)?),
    };
    if let Some(key) = session_key {
        cache_put(key, pinned.map(i64::from));
        if let Ok(client) = pool.get().await {
            match pinned {
                Some(rev) => {
                    let r = i32::try_from(rev).unwrap_or(2);
                    let _ = client
                        .execute(
                            "INSERT INTO joppa.mcp_session_contracts(session_key, contract_revision, updated_at) VALUES($1, $2, now()) ON CONFLICT(session_key) DO UPDATE SET contract_revision = EXCLUDED.contract_revision, updated_at = now()",
                            &[&key, &r],
                        )
                        .await;
                }
                None => {
                    let _ = client
                        .execute(
                            "DELETE FROM joppa.mcp_session_contracts WHERE session_key = $1",
                            &[&key],
                        )
                        .await;
                }
            }
        }
    }
    let active = pinned.unwrap_or_else(default_revision);
    let session_id = format!("jps1-{active}-{}", Uuid::new_v4().simple());
    let info = json!({
        "contract_revision": active,
        "default_contract_revision": default_revision(),
        "latest_contract_revision": LATEST,
        "min_contract_revision": MIN
    });
    Ok((active, info, session_id))
}

/// Resolve and strip `contract_revision` for one `tools/call` invocation.
pub async fn take(
    pool: &Pool,
    args: &mut Value,
    header: Option<&str>,
    mcp_session: Option<&str>,
    session_key: Option<&str>,
) -> Result<u32> {
    let from_arg = match args
        .as_object_mut()
        .and_then(|m| m.remove("contract_revision"))
    {
        None | Some(Value::Null) => None,
        Some(v) => Some(parse_value(&v)?),
    };
    if let Some(rev) = from_arg {
        return Ok(rev);
    }
    if let Some(raw) = header {
        let n: i64 = raw
            .trim()
            .parse()
            .context("contract_revision must be an integer")?;
        return validate(n);
    }
    if let Some(raw) = mcp_session
        && let Some(rev) = parse_session_id(raw)?
    {
        return Ok(rev);
    }
    if let Some(key) = session_key {
        let cached = SESSIONS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(key)
            .copied();
        let resolved = match cached {
            Some(entry) => entry,
            None => {
                let mut loaded = None;
                if let Ok(client) = pool.get().await
                    && let Ok(Some(row)) = client
                        .query_opt(
                            "SELECT contract_revision FROM joppa.mcp_session_contracts WHERE session_key = $1",
                            &[&key],
                        )
                        .await
                {
                    loaded = Some(i64::from(row.get::<_, i32>(0)));
                }
                cache_put(key, loaded);
                loaded
            }
        };
        if let Some(n) = resolved {
            return validate(n);
        }
    }
    Ok(default_revision())
}

/// Run `work` with `rev` as the active MCP reply-contract revision.
pub async fn scope<F: std::future::Future>(rev: u32, work: F) -> F::Output {
    REVISION.scope(rev, work).await
}

/// Active MCP reply-contract revision, defaulting to `default_revision()`.
pub fn current() -> u32 {
    REVISION
        .try_with(|r| *r)
        .unwrap_or_else(|_| default_revision())
}

#[cfg(test)]
mod tests {
    use super::*;

    // test:gnadtsbd
    #[test]
    fn sliding_window_keeps_ten_revisions_and_reports_oldest_supported() {
        assert_eq!(min_supported(2), 1);
        assert_eq!(min_supported(10), 1);
        assert_eq!(min_supported(12), 3);
        assert_eq!(validate_for(3, 12).unwrap(), 3);
        assert_eq!(validate_for(12, 12).unwrap(), 12);
        let old = validate_for(2, 12).unwrap_err().to_string();
        assert_eq!(
            old,
            "unsupported contract_revision 2: oldest supported contract_revision is 3 (latest is 12)"
        );
        let high = validate_for(13, 12).unwrap_err().to_string();
        assert_eq!(
            high,
            "unsupported contract_revision 13: supported range is 3 to 12"
        );
        assert_eq!(parse_session_id("jps1-1-abc").unwrap(), Some(1));
        assert_eq!(parse_session_id("jps1-2-abc").unwrap(), Some(2));
        assert!(parse_session_id("jps1-99-abc").is_err());
    }
}
