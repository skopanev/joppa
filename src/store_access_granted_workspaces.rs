//! Part of `store_access`: `granted_workspaces` and the items after it, moved from store_access.rs unchanged.
use super::*;

/// The workspaces that members granted to this email or to this Google hd, each with its role.
/// An email grant gives its role and a domain grant gives viewer. human wins.
pub async fn granted_workspaces(
    pool: &Pool,
    email: &str,
    hd: Option<&str>,
) -> Result<BTreeMap<String, String>> {
    let conn = pool.get().await?;
    let mut roles = BTreeMap::new();
    for row in conn
        .query(GRANTED, &[&email.to_ascii_lowercase(), &hd])
        .await?
    {
        add_role(&mut roles, row.get(0), row.get(1));
    }
    Ok(roles)
}

/// A browser session joins each workspace granted to its email since sign-in: the bound
/// Google email, else the configured login email. Domain grants use the hd of this session,
/// and only for a bound identity. It binds no identity. Without an email or a new grant,
/// nothing is written.
pub async fn enroll_granted(
    pool: &Pool,
    actor: &str,
    configured: Option<&str>,
    session_hd: Option<&str>,
) -> Result<()> {
    let conn = pool.get().await?;
    let bound: Option<String> = conn
        .query_opt(
            "SELECT email FROM joppa.google_identities WHERE actor=$1",
            &[&actor],
        )
        .await?
        .map(|row| row.get(0));
    let hd = bound.as_ref().and(session_hd);
    let Some(email) = bound.or_else(|| configured.map(str::to_owned)) else {
        return Ok(());
    };
    let joined: BTreeSet<String> = conn
        .query(MEMBERSHIP, &[&actor])
        .await?
        .iter()
        .map(|row| row.get(0))
        .collect();
    drop(conn);
    let missing: BTreeMap<String, String> =
        granted_workspaces(pool, &email.to_ascii_lowercase(), hd)
            .await?
            .into_iter()
            .filter(|(workspace, _)| !joined.contains(workspace))
            .collect();
    if missing.is_empty() {
        return Ok(());
    }
    commands::identifier(actor)?;
    ensure!(actor != "joppa-access", "No workspace access");
    let mut conn = pool.get().await?;
    let tx = conn.transaction().await?;
    join(&*tx, actor, &missing).await?;
    tx.commit().await?;
    Ok(())
}

/// A human member grants a workspace to an email as Read-only. A refused request stores nothing.
pub async fn grant_email(pool: &Pool, workspace: &str, actor: &str, email: &str) -> Result<Value> {
    grant_email_role(pool, workspace, actor, email, commands::VIEWER).await
}

/// A human member grants a workspace to an email with the role viewer or human. A repeated
/// grant can raise the role to human and never lowers it. A refused request stores nothing.
pub async fn grant_email_role(
    pool: &Pool,
    workspace: &str,
    actor: &str,
    email: &str,
    role: &str,
) -> Result<Value> {
    if ![commands::VIEWER, "human"].contains(&role) {
        return Err(commands::ClientField("role is viewer or human").into());
    }
    let email = email.trim().to_ascii_lowercase();
    if email.len() > 254
        || !email.split_once('@').is_some_and(|(local, domain)| {
            !local.is_empty() && !domain.is_empty() && !domain.contains('@')
        })
        || email.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return Err(commands::ClientField("a valid email is required").into());
    }
    let (workspace, _) = human_member_of(pool, workspace, actor).await?;
    let conn = pool.get().await?;
    conn.execute(
        "INSERT INTO joppa.email_grants(workspace,email,created_by,role) VALUES($1,$2,$3,$4) ON CONFLICT (workspace,email) DO UPDATE SET role='human' WHERE excluded.role='human'",
        &[&workspace, &email, &actor, &role],
    )
    .await?;
    Ok(json!({"workspace": workspace, "email": email}))
}

/// A human member grants a workspace to every email in a domain. A refused request stores
/// nothing.
pub async fn grant_domain(
    pool: &Pool,
    workspace: &str,
    actor: &str,
    domain: &str,
) -> Result<Value> {
    let domain = domain.to_ascii_lowercase();
    if domain.len() > 253
        || !domain.contains('.')
        || domain
            .chars()
            .any(|c| c == '@' || c.is_whitespace() || c.is_control())
    {
        return Err(commands::ClientField("a valid email domain is required").into());
    }
    let (workspace, _) = human_member_of(pool, workspace, actor).await?;
    let conn = pool.get().await?;
    conn.execute(
        "INSERT INTO joppa.domain_grants(workspace,domain,created_by) VALUES($1,$2,$3) ON CONFLICT DO NOTHING",
        &[&workspace, &domain, &actor],
    )
    .await?;
    Ok(json!({"workspace": workspace, "domain": domain}))
}

/// The workspaces where this actor is a human member, each with its granted emails.
pub async fn list_email_grants(pool: &Pool, actor: &str) -> Result<Value> {
    list_grants(pool, actor, "email_grants", "email", "emails").await
}

/// The workspaces where this actor is a human member, each with its granted email domains.
pub async fn list_domain_grants(pool: &Pool, actor: &str) -> Result<Value> {
    list_grants(pool, actor, "domain_grants", "domain", "domains").await
}

/// A human member removes an email grant. A missing grant changes nothing.
pub async fn revoke_email(pool: &Pool, workspace: &str, actor: &str, email: &str) -> Result<Value> {
    let email = email.trim().to_ascii_lowercase();
    let (workspace, _) = human_member_of(pool, workspace, actor).await?;
    let removed = pool
        .get()
        .await?
        .execute(
            "DELETE FROM joppa.email_grants WHERE workspace=$1 AND email=$2",
            &[&workspace, &email],
        )
        .await?;
    Ok(json!({"workspace": workspace, "email": email, "removed": removed > 0}))
}

/// A human member removes a domain grant. A missing grant changes nothing.
pub async fn revoke_domain(
    pool: &Pool,
    workspace: &str,
    actor: &str,
    domain: &str,
) -> Result<Value> {
    let domain = domain.trim().to_ascii_lowercase();
    let (workspace, _) = human_member_of(pool, workspace, actor).await?;
    let removed = pool
        .get()
        .await?
        .execute(
            "DELETE FROM joppa.domain_grants WHERE workspace=$1 AND domain=$2",
            &[&workspace, &domain],
        )
        .await?;
    Ok(json!({"workspace": workspace, "domain": domain, "removed": removed > 0}))
}

/// A human member removes a member and the email grant of that member's Google account, so
/// the member loses access at the next request. A domain grant still admits its domain. The
/// last human member stays, and so does its grant.
pub async fn remove_member(pool: &Pool, workspace: &str, actor: &str, id: &str) -> Result<Value> {
    let (workspace, members) = human_member_of(pool, workspace, actor).await?;
    ensure!(
        members.iter().any(|(m, r)| m != id && r == "human"),
        "the last human member cannot be removed"
    );
    // The write removes the email grant in the transaction of the event (store_write_operations).
    let command = Command::RemoveMember {
        id: id.into(),
        reason: "Removed in Settings".into(),
    };
    super::execute(
        pool,
        &workspace,
        actor,
        &uuid::Uuid::new_v4().to_string(),
        &command,
    )
    .await?;
    Ok(json!({"workspace": workspace, "member": id, "removed": true}))
}

/// The workspace and its members when `actor` is a human member of it. Any other member gets
/// the human member rule, and an outsider gets "Workspace not found". Reads only the meta and
/// member rows, never the full workspace state.
pub(crate) async fn human_member_of(
    pool: &Pool,
    workspace: &str,
    actor: &str,
) -> Result<(String, BTreeMap<String, String>)> {
    let conn = pool.get().await?;
    let workspace = resolve_workspace(&**conn, workspace).await?;
    access::check(&**conn, &workspace, actor, false).await?;
    let rows = conn
        .query(
            "SELECT section, key, value::text FROM joppa.state_entries
             WHERE workspace=$1 AND ((section='meta' AND key='') OR section='members')",
            &[&workspace],
        )
        .await?;
    let mut meta: Option<Value> = None;
    let mut members = BTreeMap::new();
    for row in rows {
        let section: &str = row.get(0);
        let key: String = row.get(1);
        let value: Value = serde_json::from_str(row.get(2))?;
        if section == "meta" {
            meta = Some(value);
        } else if let Some(role) = value.as_str() {
            members.insert(key, role.to_owned());
        }
    }
    let meta = meta.filter(|m| m["admin"].as_str().is_some_and(|a| !a.is_empty()));
    let Some(meta) = meta else {
        anyhow::bail!("current projection is missing; run backfill-board");
    };
    ensure!(meta["deleted_at"].is_null(), "Workspace not found");
    ensure!(
        members.get(actor).is_some_and(|r| r == "human"),
        commands::HUMAN_MEMBER_REQUIRED
    );
    Ok((workspace, members))
}
