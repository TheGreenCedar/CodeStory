## `@COMMAND@` is `cs`

Run `cs` from the repository. For an overview, `cs find --snapshot` shows starting points and calls from the existing index.

- `cs refs NAME` finds definitions and uses. Pass multiple names or exact selectors such as `path::Symbol` and `path:LINE`.
- `cs find TERM...` finds literal matches. Use `--file-glob G` to narrow the search.
- `cs find --question "DESCRIPTION"` looks for an implementation. `cs refs --changed` traces tracked edits against HEAD.
- `cs read SELECTOR...` accepts a path, `path::Symbol`, `path:LINE`, or `path:A-B`.
