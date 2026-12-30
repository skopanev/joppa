# MCP read contract

This file gives the exact shape of the MCP reads and writes. It matches `requirement:read-contract`.
MCP has no `verbose` switch. Callers pin a published reply-contract revision with
`contract_revision` (`1` or `2`, default `2`):

1. Per tool call in `params.arguments.contract_revision`.
2. Per HTTP request in header `X-Joppa-Contract-Revision`.
3. Per session at `initialize` in `params.contract_revision` (echoed in `mcp-session-id` and
   stored per bearer credential).
4. Omitted `contract_revision` uses the latest revision (`2`).

Joppa keeps at least the last 10 published reply-contract revisions working concurrently.
Any call with an older or unknown `contract_revision` fails explicitly and names the oldest
supported revision. Every MCP reply uses deterministic alphabetical key order (`BTreeMap`) and
compact single-line JSON with no byte ceiling.

## Common rules

- A page holds at most 25 items, or 100 in a `joppa_objects` list with `fields`. A missing
  `next_cursor` means the last page.
- Send the `next_cursor` value back as `cursor` (lists) or `comments_cursor`.
- Keys whose value is `null`, `""`, `[]` or `{}` are omitted, except inside `document`,
  `remote_links` and `relations`. Those stay byte for byte as stored, while `data` omits null
  and empty values and keeps `"data": {}` on an empty object. `false` and `0` stay.
- A top-level `items: []` stays when a list is empty.
- Read an omitted key as empty: no value, no list, no map, `0`.
- No key repeats another key, the address or the request. No read gives `workspace` or
  a snapshot `position`, and no read repeats the `address`, `relations_of`, `ac`, `task` or
  `target` that the request sent. A detail or revision read gives `address` only when the
  request named an alias of the object.
- No key gives a default value: a flag shows only when it is `true`. Read a missing flag as
  `false`.
- Every MCP tool reply emits compact JSON of the complete requested answer, with no byte
  ceiling and no indentation.
- Each MCP read takes a public item ID such as `joppa-R-DP6KXM62` where it takes an
  address: `address`, `parent`, `related_to` and `relations_of` of `joppa_objects`, and `parent`
  of `joppa_search`. A read of one object by its item ID gives its
  `address`. An unknown item ID is refused: `unknown object`.
- A public item ID ends with an 8-character code of uppercase letters and digits. A copy
  with a longer code reads the object of its first 8 characters.
- `workspace` is optional in `joppa_objects` when the call names a public
  item ID. The call reads the workspace of its IDs. The IDs of one call belong to one
  workspace: `the public item IDs of one call belong to one workspace`. An ID that the caller
  cannot read is `unknown object`. A call without an ID and without `workspace` is refused:
  `missing workspace`.
- MCP replies give no `item_id`. To resolve a copied public ID, send it as `query` to
  `joppa_search`: the reply gives only that object, with `exact_id: true`.

## Limits for clients that send a larger `limit`

| Tool | `limit` above the page size | Paging |
| --- | --- | --- |
| `joppa_objects` lists, also with `related_to`, `note_status` | clamped to 25, never refused | `next_cursor` and `total` |
| `joppa_objects` lists with `fields` | clamped to 100, default 25 | `next_cursor` and `total` |
| `joppa_objects` with `relations_of` | clamped to 25 | `next_cursor` and `total` |
| `joppa_objects` with `in_relation` | clamped to 25 | `next_cursor` and `total` |
| `joppa_objects` with `history: true` | fixed pages of 25 | `next_cursor` and `total` |
| `joppa_objects` comments (`fields: ["comments"]`) | 25, or `limit` 1 to 25 on a read of one address | `comments_cursor` |
| `joppa_attachments` | without `limit` all files, else 1 to 100 | `next_cursor` |
| `joppa_history` | clamped to 25, default 25 | `next_cursor` and `total` |
| `joppa_search` | clamped to 25, default 10 | `next_cursor` and `total` |
| `joppa_list` | fixed pages of 25 | `next_cursor` and `total` |

Every MCP list reply is `{items, total, next_cursor}`. `total` counts every matching entry,
also on later pages. Send `next_cursor` back as `cursor`; a missing `next_cursor` means the
last page. `limit` is 1 to 25 in every MCP list schema, except 1 to 100 in `joppa_objects`
(100 only with `fields`) and in `joppa_attachments`. Follow `next_cursor` for more.

## List mode: `joppa_objects` without `address`

Request:

```json
{"workspace": "w", "parent": "requirement:r", "limit": 25}
```

`parent` is a node address (its direct children; `depth` up to 100 reads deeper), `*` for
every node, or absent for the roots. The [node filters](#node-filters) narrow the list. Reply:

```json
{
  "total": 27,
  "next_cursor": "ac:a3",
  "items": [
    {"address": "ac:a", "title": "Each saved task has an owner", "status": "green"},
    {"address": "ac:a1", "title": "A refused save stores nothing", "status": "blue"}
  ]
}
```

- `status` is the status tone that the last write stored in the row. One query reads it.
- `fields` `["children"]` gives the number of present children of each item, also `0`.
- `fields` `["relations"]` gives the stored relations of each item, for example
  `{"depends_on": {"edges": [{"to": "ac:b"}]}}`, and `{}` for an item without relations across
  MCP lists, HTTP lists, single-address reads and multi-address reads. An edge with a pinned
  revision also gives `revision`. A read by address without `fields` omits an empty `relations`
  key and gives detail relations when non-empty.
- `fields` `["excerpt"]` gives the first 200 characters of the body with single spaces,
  `["data_keys"]` the sorted names of the data and the computed fields, and
  `["status_label"]` the label of the status, such as `2/2 passed`. A read by address takes
  them too. The read without `fields` gives none of them.
- Items come in address order. `next_cursor` is the address of the last item; the next page
  starts after it, so a new object does not move the items of a later page.
- A list of an Inbox type (`inbox: true` in `joppa_tree`) keeps the Inbox order: unprocessed
  inputs first, then processed inputs, each group in address order. Its `next_cursor` is the
  Inbox cursor.
- No `revision`, `body`, `process` or `id`. Name them with `fields`.
- The next page: `{"workspace": "w", "parent": "requirement:r", "cursor": "ac:a3"}`.

With `related_to`, `note_status` or `fields`, the list keeps the earlier
filters and order. `total` counts every matching object, also on later pages. A list in address order gives the bare address of
its last item as `next_cursor`, so one sweep may mix plain pages and pages with `fields`.
A cursor that is not an address `kind:id` is refused: `invalid object cursor`.

## Named fields

Request:

```json
{"workspace": "w", "kind": "ac", "parent": "*",
 "fields": ["revision", "present", "process.verification"]}
```

Reply item: the address and each named path, also when its value is empty.

```json
{"address": "ac:a", "revision": 3, "present": true, "process.verification": null}
```

List fields: `address`, `archived`, `data`, `computed`, `kind`, `id`, `revision`, `parent`,
`title`, `owner`, `at`, `body`, `signal`, `present`, `note_status`, `status`, `process`,
`children`, `child_counts`, `relations`, `parent_hash`, `parent_hash_current`, `parent_changed`,
`contract_hash`, `excerpt`, `data_keys`, `status_label`, `blocked`, `dependents`. The removed
keys `work_ready` and `waits_for` are refused: `work_ready was removed`.

`child_counts` comes from the status projection of the last write. It has one entry for each
type of the present direct children that have a tone, in the order of the type index:
`{"kind": "ac", "total": 6, "passed": 4}`, where `passed` counts the green children. A node
without such a child has no `child_counts`. The board shows each entry in the row, such as
`4 / 6 ACs`.

Any other first part names a data field: `source_section.title` gives
`data.source_section.title`, and a bare `tags` gives `data.tags`. An object without that
field gives null: `["nope"]` gives `"nope": null`. A list read and an `in_relation` read also
give `comments`, `comments_count`, `files`, `files_count` and `references`: one batch read of
the page loads them, only when `fields` names them. Another key of the detail read on a list
read is refused when no returned document holds it: `unknown field relation_groups`.
The text of every type is `body`: `description`, `contract`, `data.description` and
`data.contract` are refused with `use body instead of description; read joppa_help`.

`status` is the tone, as in a plain list item; `note_status` gives the Inbox state.
`body` is the full text. `data` is the full stored `document.data`, and `data.<key>` is
one of its values. No field is cut. One requirement with all its criteria takes
two reads:

```json
{"workspace": "w", "address": "requirement:r"}
{"workspace": "w", "parent": "requirement:r",
 "fields": ["title", "status", "revision", "data.body"]}
```

## Node filters

`joppa_objects`, `joppa_search` and the HTTP routes `/objects` and `/search`
take the same filters (`src/node_filter.rs`). All filters must match.

| Filter | Keeps |
| --- | --- |
| `parent` | The direct children of the node. `*`: every level. |
| `depth` | Nodes at most N levels (1 to 100) below `parent`, or below the top without a parent address. With a parent address, the default is 1. `100` reads the whole subtree. |
| `kind` | Nodes of one type or of a list of types. |
| `status` | Nodes with one tone or a tone of a list: `red`, `purple`, `yellow`, `orange`, `blue`, `green`. The tone is the `status` of a list item. The older name of `blue` reads as `blue`. `purple` marks archived nodes: a list read with `purple` also keeps the current archived nodes, and the walk below `parent` also passes archived nodes. `joppa_search` reads them only with `all_versions`. |
| `owner` | Nodes whose `data.owner` is this member ID. |
| `assignee` | Nodes whose `data.assignee` is this value: a member ID or an agent alias. Any node can have `data.assignee`. `""` keeps the nodes with no assignee: `data.assignee` is null, absent or `""`. |
| `data` | Nodes whose `document.data` contains this JSON object, as the JSONB operator `@>`. A value of a [filter dimension](schema.md#filter-dimensions), such as `{"env": "dev"}`, keeps the nodes that apply to it and gives the tones of that value. |
| `blocked` | `true`: the nodes that wait on unfinished work. `false`: the other nodes. See [Dependency work order](#dependency-work-order). |
| `data_any` | Nodes whose field matches at least one value, for each key. See [Set filters and tiers](#set-filters-and-tiers). |
| `data_all` | Nodes whose list field holds every value, for each key. |
| `data_none` | Nodes whose field matches no value of any key. A node without the field stays. |
| `range` | Nodes whose value of each field (a name or a dotted path) is within each bound `gt`, `gte`, `lt` and `lte`, for example `{"due_date": {"gte": "2026-12-09", "lte": "2026-12-15"}}`. The bounds of a field are all non-empty strings, which compare as text in byte order, or all numbers. A missing, empty or other-typed value drops the node. HTTP takes it as JSON text. |
| `has_child` | Nodes with a direct child that matches each of 1 to 10 filter objects. |
| `no_child` | Nodes with no direct child that matches any of 1 to 10 filter objects. |
| `has_parent` | Nodes whose direct parent matches each of 1 to 10 filter objects. A root never matches. A parent named by an older alias resolves. |
| `no_parent` | Nodes whose direct parent matches none of 1 to 10 filter objects. A root stays. The tree filters nest at most 2 levels together and cannot set `parent`, `depth` or `tiers`. |
| `tiers` | Nodes that match at least one of 1 to 10 filter objects. A list gives the first tier first. |

```json
{"workspace": "w", "parent": "domain:billing", "kind": ["ac"], "status": ["red", "blue"]}
{"workspace": "w", "data": {"tags": ["kyc"]}, "fields": ["title"]}
```

- Without `parent`, a filter reads every level. Without any filter, the list gives the roots.
- A list read keeps only present nodes, unless `status` names `purple`. Then
  `{"parent": "requirement:r", "status": "purple"}` gives the archived nodes below the requirement,
  `["green", "purple"]` gives the green present nodes and the archived nodes, and each archived
  item gives `present: false` when `fields` names it.
- HTTP takes `kind` and `status` comma-separated and `data` as JSON text. `?assignee=` keeps
  the nodes with no assignee. A board link with these query keys, such as
  `/?workspace=w&assignee=user-1&status=red`, opens the board with that list. The board pickers
  `owner`, `assignee` and `status` show
  the link values, and a picker change writes its value to the link. The board filters and the
  board search read every level of the tree.
- A bad value is refused: `unknown status gray; use red, purple, yellow, orange, blue, green`,
  `status purple marks archived nodes; find them with joppa_objects, or with joppa_search and all_versions`
  (a search without `all_versions`),
  `depth must be an integer from 1 to 100`, `data filter must be an object`.
- The removed filter `ready` is refused: `the ready filter was removed`.
- Indexes serve `owner`, `assignee`, the tone and `data` (migrations 039, 045 and 046).
- With `address` the filters are refused: `address cannot be combined with list filters`.
- A read with `work_filter` is refused: `work_filter was removed; use the node filters, for example kind and assignee`.

## Dependency work order

A work selector picks the open nodes that are not blocked and that unblock the most work
(`requirement:w17jbz70`, `src/dependency_sql.rs`, `src/dependency_order.rs`).
The same facts serve `joppa_objects`, the HTTP route `/objects` and `POST /api/data`.

- A `depends_on` target is satisfied in these cases:
  - The target is missing.
  - The target is archived.
  - The data of the target, with the computed values, contains the `done` rule of its type.
  - The type of the target has a status rule other than `none` and the target is green.
- `done` of a type in `set_tree_schema` is a non-empty object of data values, such as
  `{"stage": "done"}`. A typed field must accept its value. `depends_on`, `relations`,
  `links`, the process fields and null values are refused.
- `blocked` is `true` when a target of the node or of a present ancestor is not satisfied.
- `dependents` counts the present open nodes that wait on the node through a chain of
  `depends_on` edges. `A -> B -> C` gives `C` 2, `B` 1 and `A` 0. A satisfied or archived
  node has 0 and stops a chain.
- `fields: ["blocked", "dependents"]` gives `false` and `0` too, on a list, on a read by
  address and on `POST /api/data`. A card without `fields` gives `blocked` only when `true`
  and `dependents` only when above 0. A plain list item stays `{address, title, status, assignee}`.
- `order` takes a text with clauses separated by commas, or a list of 1 to 4 clauses. Each
  clause is a key with `asc` (the default) or `desc`:
  - `dependents`, `blocked`, `address`, `revision`, `title`.
  - `age` or `created`: the journal position of the first revision, oldest first with `asc`.
  - `status`: red, orange, yellow, blue, green. `priority` or `data.priority`: the order of
    `schema.priorities`, by default `p0`, `p1`, `p2`.
  - Any data field `<field>` or `data.<field>`, also a computed field. An enum field with the
    same values in each type sorts in the order of its values. Other numbers sort as numbers,
    other values as text.
- An absent value sorts last in both directions. `address` breaks each tie.
- A list with `order` gives the cursor `<position>:@<offset>`. A cursor of an older snapshot
  is refused: `object list changed, start again without cursor`.
- `order` with `address`, `relations_of`, `in_relation`, `count` or `group_by` is refused:
  `order applies only to object list reads`.

```json
{"workspace": "w", "kind": "task", "blocked": false, "order": "dependents desc,priority,age", "fields": ["title", "dependents"]}
```

## Set filters and tiers

A work selector picks an urgent node anywhere in the workspace first, else a node of a domain
queue (`ac:zk5119jk`, `ac:ow9ghazl`, `src/node_filter_sets.rs`, `src/node_filter_tiers.rs`).

- `data_any`, `data_all` and `data_none` map a data field to a string or to a list of up to
  10000 strings. A dotted key such as `delivery.state` names a nested field. The data has the
  computed fields too.
- A value matches a string field that is equal to it, or a list field that holds it.
  - `data_any` keeps the nodes that match at least one value, for each key. `[]` keeps no node.
  - `data_all` keeps the nodes whose list holds every value, for each key. `[]` keeps every node.
  - `data_none` drops the nodes that match a value of any key. `[]` drops no node.
- The GIN indexes of `document.data` and of the computed values find the candidates (migrations
  039 and 055), so no field needs its own index.
- `joppa_objects` lists, counts and groups, `joppa_search`, HTTP `/objects` and `POST /api/data`
  (`filter.data_any`, `filter.data_all`, `filter.data_none`) take them. HTTP takes JSON text.
- `tiers` takes a list of 1 to 10 filter objects of `joppa_objects` and HTTP `/objects` (JSON
  text). A read keeps a node when it matches the other filters and at least one tier.
  - A tier without `parent` reads every level, so `{}` keeps every node as the last fallback.
  - A list gives the nodes of the first tier first, then of the next tier, and so on. In each
    tier the list follows `order`, else the address. The cursor is `<position>:@<offset>`.
  - `count` and `group_by` count the kept nodes.
- Refusals: `data_any filter must be an object`, `data_any key a..b must be a field name or a
  dotted path of field names`, `data_any.tags must be a string or a list of up to 10000 strings`,
  `tiers takes 1 to 10 filter objects`, `each tier must be a filter object`, `tiers cannot nest
  tiers` and `tiers applies only to object lists and counts` (with `address`, `relations_of` or
  `in_relation`).

```json
{"workspace": "w", "kind": "task", "blocked": false, "data_none": {"tags": ["stuck", "owner-review"]},
 "tiers": [{"status": "red"}, {"parent": "domain:billing", "depth": 100}], "order": "dependents desc,age"}
```

## Counts

A list read of `joppa_objects` or HTTP `/objects` gives counts instead of items
(`src/node_counts.rs`). The counts take the node filters and count the nodes of the same list:
without a filter, the roots. Send `parent: "*"` to count every level.

- `count: true` gives `{"total": N}`.
- `group_by` takes 1 to 3 keys and gives `{"total": N, "groups": [{<key>: value, ..., "count": C}]}`.
  A key is `kind`, `status` (the status tone), `owner`, `assignee`, or a data field as `<field>`
  or `data.<field>`. A data field reads the computed fields too. `parent.data.<field>` is that
  field of the direct parent, and `ancestor:<kind>` is the address of the nearest ancestor of
  that type, from the parent up. A root has neither, so both group as null. Each group names
  its values with the keys as sent.
- A missing value groups as null. An assignee `""` groups as null.
- The groups come in the order of the key values, ascending, with null last.
- HTTP takes `?count=true` and `?group_by=kind,status`.

```json
{"workspace": "w", "parent": "*", "kind": "ac", "group_by": ["status", "assignee"]}
{"total": 9, "groups": [{"status": "blue", "assignee": "alex", "count": 2},
  {"status": "green", "assignee": null, "count": 7}]}
```

These parameters are refused with count or group_by, and the refusal names them:
`address`, `cursor`, `limit`, `fields`, `relations_of`, `in_relation`, `related_to`,
`note_status`, `revision`, `history`, `comments_cursor`, `direction` and `relation`. For example:
`count cannot be combined with limit`. `count` with `group_by` is refused, because `group_by`
also gives the total. `group_by` with 0 or more than 3 keys is refused:
`group_by takes 1 to 3 keys, not 4`.

## Reads by address

`docs/read-detail.md` gives the detail read, one revision, the revision headers, the read of
up to 100 addresses in one call, and `fields` with `address`.

## Tests

A test is a node (see [what green means](green.md)). Read the tests of a criterion and their
tones with `joppa_objects`, for example `{"workspace": "w", "parent": "ac:a", "kind": "test"}`,
and every red test with `{"workspace": "w", "kind": "test", "status": "red"}`. The tool
`joppa_tests` and the route `GET /api/workspaces/{w}/tests` were removed; a call of
`joppa_tests` is refused with `joppa_tests was removed; use joppa_objects with kind test`.

## Other read tools

Read Tasks with the node filters, for example `{"kind":"task","assignee":"alex"}`.
A call of `joppa_tasks` is refused with `joppa_tasks was removed; use joppa_objects with kind task, for example {"kind":"task","assignee":"alex"}`.

`joppa_history` and `joppa_search` lose the empty keys, `item_id` and the echo of the
request:

- `joppa_history` gives no `open`, `order`, `after`, `limit` or `signal`, and it reads no
  object signal. An entry has no `kind`, no `change` equal to its `op`, and each `at` in
  whole seconds. With `open: true`, an entry has no `status`. A record of test
  results names itself only by its address `record/N`. Read the current status of an object
  with `joppa_objects`.
- `joppa_history_mark` takes `position`, or `positions` with 1 to 25 entries. A mark of
  `positions` marks all entries or none, and its reply gives `positions` and no `reason`.
- `joppa_list` gives `{id, title}` for each workspace, and `hidden: true` only for a
  workspace that you hide. One statement reads the page and `total`.
- A `joppa_search` result in `contract_revision: 2` gives `address`, `title` and `excerpt`
  (the first text of the object, at most 200 characters). Under `contract_revision: 1`, it also
  gives `revision`. It has no `score`.
  `fields` names the keys of each hit: `title`, `excerpt`, `revision` and `status` (the
  tone). Another key is refused. It has no `kind`, `id` or `system_id`, no `req` on a requirement, and
  `workspace` only with `all_workspaces: true`. `historical`, `archived` and `exact_id`
  show only when they are `true`. The reply gives no `all_versions`, `all_workspaces`,
  `embedded`, `indexed`, `mode` or `semantic_status`, and `workspaces` only with
  `all_workspaces: true`. `total` counts every text match and
  the 100 nearest vector matches, so it can be above 100. When the query is an item ID, an
  address or a generated local ID of 8 characters `[a-z0-9]`, the reply gives only the
  exact matches, each with `exact_id: true`.

## Edges of one object

`{"workspace": "w", "relations_of": "domain:d", "direction": "incoming"}` gives the edges of
`domain:d` in pages of 25 with `total` and `next_cursor`, in the order direction, relation,
address. `direction`, `relation` and `kind` are optional filters. An item names its
`direction`, `relation` and `kind` only when the request did not send that filter. It names
`present` only when it is `false`, and `when` and `revision` when they are set. `fields`
keeps the address and the named keys: `title`, `kind`, `relation`, `direction`, `when`,
`revision` and `present`. The HTTP item keeps every key. `next_cursor` is
`direction/relation/address` of the last item. `links_of` is refused:
`links_of was removed; use relations_of`.

## Nodes of one relation

`in_relation: "swap"` (HTTP `?in_relation=swap`) gives the present holders of the key, also with
no edges, and the present targets of their edges, by 25 in address order with `total` and
`next_cursor`. Other keys than `fields`, `limit`, `cursor`: refused. An unknown key: refused.
Over MCP, `fields: ["title", "relations.swap"]` gives each item as
`{address, title, relations: {swap: ...}}`, and a `relations.<key>` outside the registry is
refused with `unknown link relation`.

## Writes

Under `contract_revision: 2` (default), `joppa_command` and `joppa_batch` return flat thin
receipts without echoing `command`, `reason`, `summary`, `system_ids` or an `object` wrapper:

- `save_object`, `archive_object` and `restore_object` return `{"address": "kind:id", "position": N, "revision": R}`.
- `set_tree_schema` returns `{"position": N, "schema_revision": R}`.
- `note`, `withdraw_note`, `detach` and `set_remote_links` return `{"address": "kind:id", "position": N}`.
- `joppa_batch` returns `{"results": [...]}` with one flat receipt per operation.

Under `contract_revision: 1`, write receipts keep the legacy `{command, object, position}`
shape. `replayed: true` marks a retry, and a first write gives no `replayed`. `joppa_attach` gives the `file`, and `joppa_attachments` the `files`,
each with its `hash` and a download `url`. Both read the attachments of the target directly.
With `removed: true`, `joppa_attachments` also gives the files detached in the last 14 days,
after the current files, newest detach first, each with `removed: true` and `removed_at`.
`limit` (1 to 100) gives one page, and `next_cursor` (the id of the last file) the next one.

## `joppa_tree`

The tree gives `schema` with its `revision`; send it with `set_tree_schema`. There is no
`current_revision`, no write header (`actor`, `at`, `position`, `reason`) and no
`status_rules` copy: each type names its `status`. A type gives `inbox` and `root` only when
they are `true`. The MCP tree gives no `statuses` or `status_colors`, and `priorities` is the
list that applies (`p0`, `p1`, `p2` by default), without `priority_levels`. A type gives no
`color`, `badge`, `index` or `title_size`, and `title_max_length` only when it is not 128.
`GET /api/workspaces/{w}/tree` keeps each of them. A type that `set_tree_schema` sends in
`types` or `put_types` over MCP keeps the stored `color`, `badge`, `index` and `title_size`
that it omits; null clears one. `workspace_key` shows only when the request named
an alias of the workspace. `joppa_help` has no tree: `section: "tree"` is refused with
`section tree was removed; use joppa_tree`. No reply gives `field_hint`.

## Titles and texts

- `data.title`: one concise statement (max 128 characters by default). A type sets its own
  maximum as `title_max_length` in `joppa_tree`; `set_tree_schema` takes `title_max_length`.
- Each other text value: concise text (max `field_max_length` of the type, default 1024 characters). Over 1 kb: prefer attach as a file. Comments have no limit.
