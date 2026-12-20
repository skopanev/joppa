//! Postgres row loader and rollup patch builder for `objects_projection_delta`.
use super::super::projection::{base_row, child_counts, patch};
use super::{Cycle, Rows, Types};
use crate::store::*;
use std::collections::{BTreeMap, BTreeSet};

impl Rows {
    pub(super) async fn read(
        client: &impl GenericClient,
        workspace: &str,
        nodes: &BTreeSet<String>,
    ) -> Result<Self> {
        let nodes: Vec<&String> = nodes.iter().collect();
        let aliases: BTreeMap<String, String> = client
            .query(
                "SELECT address,target FROM joppa.object_aliases WHERE workspace=$1 AND target=ANY($2)",
                &[&workspace, &nodes],
            )
            .await?
            .iter()
            .map(|r| (r.get(0), r.get(1)))
            .collect();
        let keys: Vec<&String> = nodes.iter().copied().chain(aliases.keys()).collect();
        let resolve = |a: String| aliases.get(&a).cloned().unwrap_or(a);
        let links = client
            .query(
                "SELECT source,target FROM joppa.object_links WHERE workspace=$1 AND target=ANY($2) AND (relation IN ('depends_on','related') OR relation LIKE 'reference:%')",
                &[&workspace, &keys],
            )
            .await?;
        let sources: Vec<String> = links.iter().map(|r| r.get(0)).collect();
        let mut out = Rows::default();
        let mut present = BTreeSet::new();
        let mut addrs: Vec<&str> = nodes.iter().map(|s| s.as_str()).collect();
        addrs.extend(sources.iter().map(String::as_str));
        addrs.sort_unstable();
        addrs.dedup();
        let sql = "SELECT address,kind,signal::text,process::text,parent,present,rollup::text,test_status::text,dim_tones::text FROM joppa.objects WHERE workspace=$1 AND address=ANY($2) UNION SELECT address,kind,signal::text,process::text,parent,present,rollup::text,test_status::text,dim_tones::text FROM joppa.objects WHERE workspace=$1 AND parent=ANY($3)";
        for r in client.query(sql, &[&workspace, &addrs, &keys]).await? {
            let item = base_row(&r);
            let address: String = r.get(0);
            let parse = |i: usize| {
                r.get::<_, Option<String>>(i)
                    .and_then(|s| serde_json::from_str(&s).ok())
                    .unwrap_or(Value::Null)
            };
            if item["present"] == true {
                present.insert(address.clone());
                out.dim_tones.insert(address.clone(), parse(8));
                if let Some(p) = item["parent"].as_str() {
                    out.children
                        .entry(resolve(p.to_owned()))
                        .or_default()
                        .push(address.clone());
                }
            }
            out.stored.insert(address.clone(), (parse(6), parse(7)));
            out.base.insert(address, item);
        }
        for r in links {
            let (source, target): (String, String) = (r.get(0), r.get(1));
            if present.contains(&source) {
                out.linked
                    .entry(resolve(target))
                    .or_default()
                    .insert(source);
            }
        }
        Ok(out)
    }

    /// The new rollup of each recomputed node, or a cycle.
    pub(super) fn patches(
        &self,
        types: &Types,
        nodes: &BTreeSet<String>,
    ) -> std::result::Result<Vec<Value>, Cycle> {
        let mut tones = BTreeMap::new();
        for address in nodes {
            self.tone(address, types, nodes, &mut tones, &mut BTreeSet::new())?;
        }
        let mut out = vec![];
        for address in nodes {
            let Some(base) = self.base.get(address) else {
                continue;
            };
            let mut item = base.clone();
            if base["present"] == false {
                item["signal"]["tone"] = json!(crate::status_colors::ARCHIVED_TONE);
                item["signal"]["label"] = json!("Archived");
            } else if let Some(Some(tone)) = tones.get(address) {
                item["signal"]["label"] = json!(self.label(address, types, tone));
                item["signal"]["tone"] = json!(tone);
            }
            let toned: Vec<(&str, &str)> = self
                .children
                .get(address)
                .into_iter()
                .flatten()
                .filter_map(|c| Some((c.as_str(), self.tone_of(c, nodes, &tones, types)?)))
                .collect();
            if let Some(counts) = child_counts(toned, types) {
                item["child_counts"] = counts;
            }
            out.push(patch(base, &item));
        }
        Ok(out)
    }
}
