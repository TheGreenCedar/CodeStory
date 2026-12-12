# Upgrading CodeStory

## From 0.17.7 to 0.18

Refresh the plugin package and open a fresh host session. The plugin selects
its matching CLI. Existing named-tool clients can keep their MCP settings.
The opt-in `lean` profile exposes `find`, `refs`, and `read`. Clients that
select `family-v1` use `call` and `describe`.

Custom clients that validate MCP output should fetch the tool catalog again
after upgrading. The 20 named tools retain their names. On the two newer
protocol revisions, `context`, `packet`, `search` and `snippet` can return
new fields. An application that keeps a strict 0.17.7 output schema can reject
those replies.

If you may need to return to 0.17.7, [back up the complete cache](#cache-upgrade-and-rollback)
before the first refresh. A copy of the project directory alone can leave
search without its shared files.

Lookups can read live files during a rebuild. A core-only refresh restores
navigation first. If full search is still unavailable, follow the
`retrieval index` command printed by the CLI. The new client waits for an
idle 0.17.7 embedding server to exit. If the server is busy, finish its
current work before trying again.

## From 0.17.5 to 0.17.6

CodeStory 0.17.6 adopts publication schema 3. This is a breaking response-schema
change for integrations built against 0.17.5. Install the matching plugin and
CLI together, start a fresh host session, and update custom consumers before
using the new responses. MCP protocol negotiation does not translate schema 3
back to schema 2.

Agents can discover candidates, inspect source and follow relationships in any
useful order. Native search and source reads remain available. Automatic packets
are explicit experiments and never decide whether an investigation is complete.

## Read evidence rows

| 0.17.5 consumer | 0.17.6 consumer |
| --- | --- |
| Search `hits` and `query_assessment` | Read `evidence`, `status`, `gaps` and `retrieval`. |
| Older context/citation shape | Read `target`, `evidence`, `status` and `gaps`. |
| Packet `answer`, `support` or `disposition` | Inspect `evidence` and `gaps`; `answer_sufficiency` is `not_asserted`. |
| Response assumed compatible after MCP negotiation | Require publication schema 3 and minimum compatible schema 3. |

For modern MCP profiles, read `result.structuredContent`; older supported
profiles return the same JSON document in `result.content[0].text`. Handle tool
errors and preparation responses before treating the document as evidence.

```js
if (result.isError) throw new Error(result.content[0].text);
const evidence = result.structuredContent ?? JSON.parse(result.content[0].text);
if (evidence.kind === "preparing") {
  // Wait evidence.retry_after_ms, then retry the unchanged request.
} else {
  for (const row of evidence.evidence ?? []) {
    // Preserve row.identity, row.path and nullable row.symbol_id/line bounds.
    // Inspect row.excerpt or read the source when the claim needs more context.
  }
  // Keep evidence.publication and disclose material evidence.gaps.
}
```

A concrete navigation sequence can discover a symbol and inspect the selected
result without a packet:

```js
const found = await search({project, query: "handleRequest", repo_text: "off"});
// Select using path, scope and source if there is more than one candidate.
const selected = chooseCandidate(found.evidence);
if (selected.symbol_id !== null) {
  await context({project, id: selected.symbol_id});
}
// Native source reads and additional relationship operations remain available.
```

These examples show consumer logic, not a new JavaScript SDK. Use the actual
host's MCP bindings. Nullable excerpts and line bounds stay nullable; a missing
result is not an absence proof. `repo_text: "off"` requires an existing complete
core publication and does not prepare embeddings.

## Request the framework catalog when needed

`files` still returns project file counts, language support tiers, errors,
exclusions and coverage gaps by default. Its global framework capability
catalog is now opt-in: pass `include_framework_coverage: true` through MCP or
`--include-framework-coverage` on the CLI. This returns the complete catalog,
independent of file filters.

When `summary.framework_route_coverage_included` is false, the empty
`framework_route_coverage` array means the catalog was omitted. It does not
mean that no frameworks are supported. Older responses lack the inclusion
marker; do not infer their inclusion state from a missing marker.

## Update packet requests

| Removed input | Replacement |
| --- | --- |
| MCP `task_class`; CLI `--task-class` | Omit it. The question is not routed through an answer taxonomy. |
| MCP `extra_probes`; CLI `--extra-probe` | Use tagged `probes` / repeated `--probe` only for known selectors or explicit free queries. |
| MCP `include_evidence`; CLI `--no-evidence` on packet | Omit it. Evidence is part of the packet contract. |
| CLI `--step-trace-out` | Use `--diagnostics-out` for the separate diagnostic projection. |

Obsolete fields are rejected, not silently ignored. This table describes packet
requests; use each other tool's own advertised schema.

```json
{
  "project": "/absolute/repository",
  "question": "How does request authentication reach the handler?",
  "probes": [{"kind": "exact_path", "path": "src/auth.ts"}]
}
```

The exact path above is appropriate only if it is already known. Do not invent
paths or expected answer stages to fill probes. A CLI equivalent is:

```sh
codestory-cli packet --project /absolute/repository \
  --question "How does request authentication reach the handler?" \
  --probe '{"kind":"exact_path","path":"src/auth.ts"}' \
  --diagnostics-out /absolute/output/packet-diagnostics.json --format json
```

Packets retain at most sixteen evidence rows and a complete MCP result of
16 KiB. An offered continuation is limited to one round with the unchanged
question and returned publication pins. These bounds do not restrict ordinary
source exploration. The default MCP catalog does not expose the experimental
indexed-call verifier.

## Cache upgrade and rollback

Stop the clients using the cache. Save the whole cache root, including the
shared retrieval files and annotations, with the verified plugin and CLI
archive for the version you are leaving. Keep the archive checksum.

To roll back, stop the newer clients and reopen the saved cache with the
matching older plugin and CLI. Keep the newer cache separately for annotations
added after the backup. If 0.17.7 reports `embedding_server_draining` on
its first search, let the newer server exit and retry the search. If files
have been edited since the backup, let the old CLI refresh its index and
search data before requesting results with `--refresh none`.

Managed preparation upgrades or rebuilds derived data. It preserves bookmarks
and user annotations separately before replacing the core. An interrupted
legacy upgrade triggers a complete refresh. Only a complete core can become
the rollback generation. Leave the cache in place during a normal upgrade.

Incremental refresh stays incremental on filesystems without native file
cloning. CodeStory copies the sealed core image in cancellable chunks when a
native clone is unavailable. A low-space check refuses the stage before writing
it and reports required and available cache-volume bytes; the previous
publication remains usable. During the first upgrade, preserving a complete
legacy core as the rollback generation still uses a coherent SQLite backup.
That one-time copy is cancellable and can take time proportional to the old
database size; the old core remains in place until a complete replacement is
published.

After that first publication commits, CodeStory retires the redundant
standalone database and its verified SQLite sidecars. The immutable rollback
generation remains available while its rollback pointer or retrieval bindings
need it. If an old file is in use or its identity has changed, cleanup is
deferred and retried on a later publication or retention pass. Status, doctor,
and readiness report pending retirement without performing cleanup; cache
inventory lists standalone legacy bytes separately. User annotations are
preserved in their own sidecar.

Use explicit isolated roots for upgrade tests. If preparation fails, preserve
its diagnostic and previous publication before taking the focused recovery
steps in [Troubleshooting](troubleshooting.md). Do not delete the user's cache to
make an upgrade test pass.
