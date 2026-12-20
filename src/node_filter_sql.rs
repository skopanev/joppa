//! The SQL of the node filters: the descendants of the parent and one clause on the alias `o`.
use super::NodeFilter;
use anyhow::Result;
use tokio_postgres::GenericClient;
use tokio_postgres::types::ToSql;
#[path = "node_filter_envelope.rs"]
mod envelope;
#[path = "node_filter_keep.rs"]
mod keep;
#[path = "node_filter_tiers.rs"]
mod tiers;
pub use keep::{Kept, kept_by_sets};
pub use tiers::{Ranks, bind, tiers};

#[derive(Clone)]
pub struct Bound {
    workspace: String,
    descendants: Option<Vec<String>>,
    exclude: bool,
    roots: bool,
    filter: NodeFilter,
    data: Option<String>,
    pub combination: Option<String>,
    envelope: bool,
    computed: usize,
    pub ranks: Option<Ranks>,
}

/// The refusal of the archived tone in a read that keeps only present nodes.
pub const ARCHIVED_REFUSAL: &str = "status purple marks archived nodes; find them with joppa_objects, or with joppa_search and all_versions";

/// The descendants of $2, or the top nodes when $2 is null, within depth $3. $4 also walks
/// below archived nodes. A child names its parent by its address or by an old alias of it, and
/// a node without an alias adds no null key to the join.
/// Each step joins the parent key by the index on objects(workspace, parent), so a step does
/// not compare each node with each parent.
pub const SUBTREE: &str = "WITH RECURSIVE node(address) AS (
        SELECT COALESCE((SELECT target FROM joppa.object_aliases WHERE workspace=$1 AND address=$2),$2)
    ), sub(address,depth) AS (
        SELECT c.address,1 FROM joppa.objects c
            WHERE $2::text IS NULL AND c.workspace=$1 AND c.parent IS NULL AND (c.present OR $4)
        UNION
        SELECT c.address,1 FROM node n
            LEFT JOIN joppa.object_aliases a ON a.workspace=$1 AND a.target=n.address
            CROSS JOIN LATERAL (VALUES (n.address),(a.address)) k(key)
            JOIN joppa.objects c ON c.workspace=$1 AND c.parent=k.key AND (c.present OR $4)
            WHERE k.key IS NOT NULL
        UNION
        SELECT c.address,s.depth+1 FROM sub s
            LEFT JOIN joppa.object_aliases a ON a.workspace=$1 AND a.target=s.address
            CROSS JOIN LATERAL (VALUES (s.address),(a.address)) k(key)
            JOIN joppa.objects c ON c.workspace=$1 AND c.parent=k.key AND (c.present OR $4)
            WHERE k.key IS NOT NULL AND ($3::int IS NULL OR s.depth<$3)
    ) SELECT DISTINCT address FROM sub";

/// The bind of the filters without tiers. `roots` keeps only root nodes when no filter
/// narrows the read. `archived` also walks below archived nodes.
pub(super) async fn plain(
    client: &impl GenericClient,
    workspace: &str,
    filter: &NodeFilter,
    roots: bool,
    archived: bool,
) -> Result<Bound> {
    plain_within(client, workspace, filter, roots, archived, None).await
}

/// `plain` narrowed by an optional candidate set `within` (used by `tiers::rank` so inner
/// tiers never scan the full workspace outside the remaining candidates).
pub(super) async fn plain_within(
    client: &impl GenericClient,
    workspace: &str,
    filter: &NodeFilter,
    roots: bool,
    archived: bool,
    within: Option<&std::collections::BTreeSet<String>>,
) -> Result<Bound> {
    anyhow::ensure!(archived || !filter.archived(), ARCHIVED_REFUSAL);
    let set = Box::pin(super::lists::walk(client, workspace, filter, archived)).await?;
    let start = Kept {
        set,
        exclude: false,
    };
    let narrow = keep::narrow(client, workspace, filter, archived, start, within);
    let kept = Box::pin(narrow).await?;
    let (descendants, exclude) = (kept.set.map(|s| s.into_iter().collect()), kept.exclude);
    let envelope::Data {
        text: data,
        key: combination,
        envelope,
        computed,
    } = envelope::data(client, workspace, filter.data.as_deref()).await?;
    Ok(Bound {
        workspace: workspace.to_owned(),
        descendants,
        exclude,
        roots: roots && filter.parent.is_none() && filter.parents.is_none() && !filter.narrows(),
        filter: filter.clone(),
        data,
        combination,
        envelope,
        computed,
        ranks: None,
    })
}

impl Bound {
    /// The clause that keeps only `addresses` of the workspace and applies no other filter.
    pub fn within(workspace: &str, addresses: Vec<String>) -> Self {
        Bound {
            workspace: workspace.to_owned(),
            descendants: Some(addresses),
            exclude: false,
            roots: false,
            filter: NodeFilter::default(),
            data: None,
            combination: None,
            envelope: false,
            computed: 0,
            ranks: None,
        }
    }

    /// The SQL clause on the alias `o`, with the parameters `$first` to `$first+7`.
    pub fn clause(&self, first: usize) -> String {
        self.clause_at(std::array::from_fn(|i| first + i))
    }

    /// The SQL clause on the alias `o`, with these numbers for the 8 parameters of `params`.
    /// The text has only the conditions of the filters that are set, and an unset filter
    /// keeps only a test of its null parameter. So a generic plan of the text also reads the
    /// descendants by the primary key, and no `IS NULL OR` hides an index.
    pub fn clause_at(&self, numbers: [usize; 8]) -> String {
        let [w, d, r, k, s, ow, a, data] = numbers.map(|n| format!("${n}"));
        let f = &self.filter;
        let set = [
            (
                self.descendants.is_some(),
                match self.exclude {
                    true => format!("o.workspace={w} AND NOT o.address=ANY({d}::text[])"),
                    false => format!("o.workspace={w} AND o.address=ANY({d}::text[])"),
                },
                format!("{w}::text IS NULL AND {d}::text[] IS NULL"),
            ),
            (
                self.roots,
                format!("{r}::boolean AND o.parent IS NULL"),
                format!("NOT {r}::boolean"),
            ),
            (
                f.kinds.is_some(),
                format!("o.kind=ANY({k}::text[])"),
                format!("{k}::text[] IS NULL"),
            ),
            (
                f.statuses.is_some(),
                match self.combination {
                    Some(_) => format!(
                        "COALESCE(o.dim_tones->>({data}::text::jsonb->>'key'),{TONE})=ANY({s}::text[])"
                    ),
                    None => format!("{TONE}=ANY({s}::text[])"),
                },
                format!("{s}::text[] IS NULL"),
            ),
            (
                f.owner.is_some(),
                format!("o.owner={ow}::text"),
                format!("{ow}::text IS NULL"),
            ),
            (
                // keep::narrow drops the assigned nodes for `assignee: ""`.
                f.assignee.as_deref().is_some_and(|a| !a.is_empty()),
                format!("{ASSIGNEE}={a}::text"),
                format!("{a}::text IS NULL"),
            ),
            (
                self.data.is_some(),
                match self.envelope {
                    // A node applies unless it or an ancestor names other values of a dimension.
                    true => format!(
                        "({data}::text::jsonb->'data' IS NULL OR o.document->'data' @> ({data}::text::jsonb->'data')){} AND NOT EXISTS (SELECT 1 FROM jsonb_each_text({data}::text::jsonb->'combination') c WHERE o.dims ? c.key AND NOT (o.dims->c.key) ? c.value)",
                        crate::computed_fields::filter_clause(&data, self.computed)
                    ),
                    false => format!("o.document->'data' @> {data}::text::jsonb"),
                },
                format!("{data}::text IS NULL"),
            ),
        ];
        let parts: Vec<String> = set
            .into_iter()
            .map(|(on, when, unset)| format!("({})", if on { when } else { unset }))
            .collect();
        parts.join(" AND ")
    }

    /// The 8 parameters of the clause, in its order.
    pub fn params(&self) -> [&(dyn ToSql + Sync); 8] {
        [
            if self.descendants.is_some() {
                &self.workspace
            } else {
                &NONE
            },
            &self.descendants,
            &self.roots,
            &self.filter.kinds,
            &self.filter.statuses,
            &self.filter.owner,
            match self.filter.assignee.as_deref() {
                Some("") => &NONE,
                _ => &self.filter.assignee,
            },
            &self.data,
        ]
    }

    /// True when the clause can drop a node.
    pub fn narrows(&self) -> bool {
        self.roots || self.descendants.is_some() || self.filter.narrows()
    }

    /// True when no condition of `clause` can drop a node.
    pub(super) fn keeps_all(&self) -> bool {
        !self.roots
            && self.descendants.is_none()
            && self.filter.kinds.is_none()
            && self.filter.statuses.is_none()
            && self.filter.owner.is_none()
            && self.filter.assignee.is_none()
            && self.data.is_none()
    }

    /// True when the bound address set is empty and cannot match any node.
    pub(super) fn is_empty(&self) -> bool {
        !self.exclude && self.descendants.as_ref().is_some_and(Vec::is_empty)
    }

    /// The narrow workspace and candidate address set when bounded to at most `max` addresses.
    pub fn narrow_addresses(&self, max: usize) -> Option<(&str, &[String])> {
        let list = (!self.exclude).then_some(self.descendants.as_deref())??;
        (list.len() <= max).then_some((self.workspace.as_str(), list))
    }
}

static NONE: Option<String> = None;

/// The stored tone of a node, as each list item gives it.
pub const TONE: &str = "COALESCE(o.rollup->'signal'->>'tone',o.signal->>'tone')";
/// The assignee of a node: the document field `assignee`.
pub const ASSIGNEE: &str = "(o.document->'data'->>'assignee')";
