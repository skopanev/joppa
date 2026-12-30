# MCP reads by address

This file gives the exact shape of the `joppa_objects` reads by `address`. It matches
`requirement:read-contract`. `docs/read-contract.md` gives the common rules and the lists.

## Detail mode: `joppa_objects` with `address`

Under `contract_revision: 2` (default), `{"workspace": "w", "address": "task:t"}` without
`fields` returns the minimum object only:

```json
{
  "data": {"body": "...", "owner": "owner", "title": "..."},
  "parent": "ac:a",
  "relations": {
    "depends_on": {"edges": [{"revision": 2, "to": "task:u"}]},
    "related": {"edges": [{"to": "ac:b"}]}
  }
}
```

- `data` is always present (`{}` when empty). Null and empty values inside `data` are omitted,
  while `false` and `0` stay.
- `parent` shows when non-null. `relations` shows when non-empty and carries stored outgoing
  edges (`to`, `when`, `revision`, `color`) without `title`, `current_revision` or `present`
  copies. `present: false` shows only on an archived object under `all_versions: true`.
- `address` shows only when the call used an alias or a public item ID, and on each item of a
  multi-address read (`2` to `100` addresses).
- Without `fields`, `contract_revision: 2` omits `revision`, `status`, `comments`,
  `comments_count`, `files`, `files_count`, `computed`, `process`, `parent_hash`,
  `parent_changed`, `relation_groups`, `blocked`, `dependents`, `remote_links`, `result`,
  `references` and `child_counts`. Send `fields` to request any of them.
- Under `contract_revision: 1`, a read without `fields` returns the legacy card (`revision`,
  `status`, `computed`, titled `relations`, `relation_groups`, `parent_hash`, `remote_links`,
  `result`, plus non-zero `comments_count`, `files_count`, `dependents` and `blocked: true`).

- The server reads 1 to 100 addresses in one snapshot. Each fact takes at most one query for
  all addresses, and a read with `fields` loads only the facts that its fields need.
- `data` holds what the authors wrote, with null and empty values omitted (`"data": {}` when
  empty). `fields: ["computed"]` or `["computed.<key>"]` gives the computed values on an
  address read and on a list, `{}` when there is none and on an older revision. A bare name
  such as `["stage"]`, the data filter and `group_by` read the data, else the computed value.
  The HTTP `/api` read keeps the computed values in `data`.
- `fields: ["comments_active"]` gives a page of the comments that are not withdrawn, and
  `["comments_latest"]` the newest 5 of them in time order. On a read of one address, `limit`
  (1 to 25) sizes the page of `comments` and `comments_active`.
- `fields: ["comments_count"]` counts the comments without the withdrawn ones, and
  `["files_count"]` the attached files, also `0`.
- The default detail read omits `comments`, `comments_count`, `files`, `files_count`,
  `child_counts`, `references`, `computed`, `process`, `blocked`, `dependents`,
  `relation_groups`, `parent_hash`, `parent_changed`, `remote_links` and `result`. `fields`
  gives them on request. The HTTP `/api` read keeps `child_counts`, `references`, the files
  with their download `url` and `relation_groups` with `direction`.
- `revision` is the current revision. Send it with `save_object`.
- `parent` stays as stored, and `data` omits null and empty values. A root object has no `parent`.
- There are no `workspace`, `workspace_key`, `address`, `position`, `document`, `kind`,
  `id`, `current_revision`, `revision_count`, `historical` or `metadata_scope` keys. The
  actor, time and reason of a revision come with `history: true` or `revision: N`.
- `present: false` marks an archived object. A present object has no `present` key.
- `relations` gives every key with its `title` and all its edges, without pages: `to`, `when`,
  `color` and the `title` of the target. A pinned edge adds its `revision` pin and the
  `current_revision` of the target. `present: false` marks an archived target. A key without
  edges keeps `edges: []`. A key gives its `color` and its `facts` (plain addresses) as stored.
- `save_object` takes the relations back as they are. It ignores `title` of an edge,
  `current_revision` and `present`.
- `fields: ["comments"]` gives the comment page in time order. A comment has no `author` or
  `created_at` when they repeat `actor` and `at`, and no `withdrawn: false`.
- `relation_groups` counts the incoming edges by relation and kind, without a `direction`.
- `fields: ["references"]` gives the title of each object that a data field names.
- An object without comments has no `comments` key. An object without relations has no
  `relations` key.
- `fields: ["files"]` lists the attachments as `{id, name, size, content_type, at}`, newest
  first. `joppa_attachments` gives the `hash` and the download `url`. `annotations` has no
  `attachments` copy.
- `process` is the same for every type: `annotation_address`, `verification` and the `status`
  of an inbox type. `annotation_address` shows only when it
  differs from the address.
- `verification` shows only the `pass` or `fail` of a finished run.
- `process.status` of a Note shows only when it differs from `data.status`.
- An object without remote links has no `remote_links` or `remote_review_required`. Read
  them as `[]` and `false`. Its `remote_links_revision` shows only when it is above 0: send
  a missing one as 0 with `set_remote_links`.
- Next comment page: `{"workspace": "w", "address": "task:t", "comments_cursor": "25"}`.
  Without `fields` it reads as `fields: ["comments"]`: the reply gives only `comments`.
- `comments_cursor` is an offset. A comment added between two reads moves the later items
  by one place. Read the first page again for a stable view.
- `relations_of` reads the edges in both directions in pages of 25.

## One revision and the revision headers

`{"workspace": "w", "address": "task:t", "revision": 1}` gives revision 1 as `revision`,
`parent`, `data` and `relations`, with `current_revision`. A revision stored before the
relations gives its links as relations by the replay rule. `present: false` marks an archived
revision. It gives no `document`, `historical`, actor, time, reason, status, process, comments
or link counts.

`{"workspace": "w", "address": "task:t", "history": true}` gives the revision headers,
oldest first, in pages of 25. Send `next_cursor` back as `cursor` for the next page:

```json
{"current_revision": 3, "total": 3,
 "items": [{"revision": 1, "at": "...", "actor": "bot", "reason": "Create"},
           {"revision": 2, "at": "...", "actor": "bot", "reason": "Sharper contract"},
           {"revision": 3, "at": "...", "actor": "bot", "reason": "Assign the work"}]}
```

## More addresses in one read

`address` takes 1 to 100 addresses separated by commas. Spaces around
an address are ignored.

```json
{"workspace": "w", "address": "ac:a,requirement:r"}
```

One address gives the object itself, as above. 2 to 100 addresses give `{"items": [...]}`
in the order of the request. Each item is the detail of one object with its `address`. A
duplicate address gives the object again, and an alias or a public item ID gives its object:

```json
{"items": [{"address": "ac:a", "revision": 2, "parent": "requirement:r", "data": {}},
           {"address": "requirement:r", "revision": 5, "data": {}}]}
```

- More than 100 addresses are refused: `at most 100 addresses in one call`.
- An empty address is refused: `empty address in the address list`.
- `history`, `revision` and `comments_cursor` need one address. With more addresses they are
  refused: `history, revision and comments_cursor read one address`.
- With `2` to `100` addresses, unknown addresses go into `missing` and archived addresses
  (without `all_versions: true`) go into `archived`. One unknown address alone is refused:
  `unknown object: <address>`. Every multi-address and single-address read returns in full with
  no byte ceiling.

## Named fields of an object read by its address

`fields` with `address` gives only the named paths. `address` shows only for 2 to 100
addresses, or when the request named an alias. Name `revision` to get the revision.

```json
{"workspace": "w", "address": "ac:a,requirement:r", "fields": ["title", "status"]}
```

```json
{"items": [{"address": "ac:a", "title": "A", "status": "green"},
           {"address": "requirement:r", "title": "R", "status": "blue"}]}
```

- A list field has the value of the list item: `status` is the tone, `status.label` gives
  the label, and `body` is the full text, the same as `data.body`.
  `docs/read-contract.md` names the list fields.
- A detail key gives its value in the detail read: `relations`, `comments`, `comments_active`,
  `comments_latest`, `comments_count`, `files`, `files_count`, `references`, `relation_groups`,
  `remote_links`, `remote_review_required`, `remote_links_revision`, `child_workspace`,
  `annotations`, `result`, `current_revision` and `historical`. A key that the detail omits
  gives `null`, except `relations` which gives `{}` when the node has no relations.
- Any other first part names a document field: `note` gives `data.note`. The rules of
  `docs/read-contract.md` refuse an unknown path and the old text fields `description` and
  `contract`.
- `fields` reads the current revision, or the revision that `revision` names. Then the
  document fields and `revision` come from that revision, and the state fields (`status`,
  `signal`, `process`, `children`) stay current. With
  `history` it is refused: `fields reads one revision; history gives the revision headers`.
