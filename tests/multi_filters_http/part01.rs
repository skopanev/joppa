// Part 1 of tests/multi_filters_http.rs: nominal multi-parent list reads, global priority
// ordering, 2-tier ranking across 3 roots, counts, group_by, and wildcard parent lists.

// ac:vqru4rkb
// test:qdgd1v5c
#[tokio::test]
#[ignore = "requires isolated JOPPA_TEST_DATABASE_URL"]
async fn multi_filters_nominal_parent_list_order_tiers_counts_and_groups() -> Result<()> {
    let w = record_world::world(&[]).await?;
    let _stamp = seed_multi(&w).await?;

    let roots = json!(["domain:d1", "domain:d2", "tech:t1"]);
    let ordered = w
        .mcp(
            &w.bot,
            "joppa_objects",
            json!({
                "parent": roots,
                "depth": 2,
                "kind": "ac",
                "order": ["priority", "age"]
            }),
        )
        .await?
        .map_err(anyhow::Error::msg)?;
    ensure!(
        addrs(&ordered, true) == ["ac:t1", "ac:d1", "ac:d2"],
        "expected global priority order [ac:t1, ac:d1, ac:d2], got: {ordered}"
    );

    // Direct children (default depth 1) of the 3 roots are [r1, r2, rt] without r3.
    let depth1 = w
        .mcp(&w.bot, "joppa_objects", json!({"parent": roots}))
        .await?
        .map_err(anyhow::Error::msg)?;
    ensure!(
        addrs(&depth1, false) == ["requirement:r1", "requirement:r2", "requirement:rt"],
        "unexpected default depth=1 children: {depth1}"
    );

    // 2 tiers across 3 roots: tier 1 (stale) ranks [ac:d1, ac:d2] before tier 2 (normal) [ac:t1].
    let tiered = w
        .mcp(
            &w.bot,
            "joppa_objects",
            json!({
                "kind": "ac",
                "order": ["priority", "age"],
                "tiers": [
                    {"parent": roots, "depth": 2, "data_all": {"tags": ["stale"]}},
                    {"parent": roots, "depth": 2, "data_all": {"tags": ["normal"]}}
                ]
            }),
        )
        .await?
        .map_err(anyhow::Error::msg)?;
    ensure!(
        addrs(&tiered, true) == ["ac:d1", "ac:d2", "ac:t1"],
        "expected 2-tier order [ac:d1, ac:d2, ac:t1], got: {tiered}"
    );

    let counted = w
        .mcp(
            &w.bot,
            "joppa_objects",
            json!({"parent": roots, "depth": 2, "kind": "ac", "count": true}),
        )
        .await?
        .map_err(anyhow::Error::msg)?;
    ensure!(counted["total"] == 3, "expected total 3, got: {counted}");

    let grouped = w
        .mcp(
            &w.bot,
            "joppa_objects",
            json!({"parent": roots, "depth": 2, "kind": "ac", "group_by": ["owner"]}),
        )
        .await?
        .map_err(anyhow::Error::msg)?;
    ensure!(grouped["total"] == 3, "expected grouped total 3: {grouped}");

    // Including "*" in a parent list keeps every level, including excluded domain:d3.
    let star = w
        .mcp(
            &w.bot,
            "joppa_objects",
            json!({"parent": ["domain:d1", "*"], "kind": "ac"}),
        )
        .await?
        .map_err(anyhow::Error::msg)?;
    let got_star = addrs(&star, false);
    for expected in ["ac:d1", "ac:d2", "ac:d3", "ac:t1"] {
        ensure!(
            got_star.contains(&expected.to_owned()),
            "missing {expected} in wildcard parent list: {got_star:?}"
        );
    }

    // Verify zero correlated SubPlan on multi-parent recursive CTE.
    let conn = w.pool.get().await?;
    let plan_rows = conn
        .query(
            "EXPLAIN WITH RECURSIVE node(address) AS (
                SELECT COALESCE(t.target,p) FROM unnest($2::text[]) p
                    LEFT JOIN joppa.object_aliases t ON t.workspace=$1 AND t.address=p
            ), sub(address,depth) AS (
                SELECT c.address,1 FROM node n
                    LEFT JOIN joppa.object_aliases a ON a.workspace=$1 AND a.target=n.address
                    CROSS JOIN LATERAL (VALUES (n.address),(a.address)) k(key)
                    JOIN joppa.objects c ON c.workspace=$1 AND c.parent=k.key AND (c.present OR $4)
                UNION
                SELECT c.address,s.depth+1 FROM sub s
                    LEFT JOIN joppa.object_aliases a ON a.workspace=$1 AND a.target=s.address
                    CROSS JOIN LATERAL (VALUES (s.address),(a.address)) k(key)
                    JOIN joppa.objects c ON c.workspace=$1 AND c.parent=k.key AND (c.present OR $4)
                    WHERE $3::int IS NULL OR s.depth<$3
            ) SELECT DISTINCT address FROM sub",
            &[&w.ws, &vec!["domain:d1", "tech:t1"], &Some(2i32), &false],
        )
        .await?;
    let plan: String = plan_rows
        .iter()
        .map(|r| r.get::<_, String>(0))
        .collect::<Vec<_>>()
        .join("\n");
    ensure!(!plan.contains("SubPlan"), "unexpected SubPlan: {plan}");
    Ok(())
}
