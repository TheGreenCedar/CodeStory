# Claude Code

The Claude Code plugin includes the grounding skill. Configure MCP separately
if the plugin has not connected the server. Agents can also use the CLI.

## Set up shell lookups

With the 0.18 CLI installed, run `codestory-cli setup claude-code` and open a
fresh session. It writes the launcher path to the configured `CLAUDE.md`. Use
`--repo` for the current Git root and `--remove` at the same scope to remove
the note. The separate plugin and MCP setup below adds indexed navigation.

## Install the plugin

From a terminal:

```bash
claude plugin marketplace add TheGreenCedar/AgentPluginMarketplace --ref main
claude plugin install codestory@TheGreenCedar --scope project
```

Or from a Claude Code session:

```text
/plugin marketplace add TheGreenCedar/AgentPluginMarketplace
/plugin install codestory@TheGreenCedar --scope project
```

For local development from this checkout:

```bash
claude plugin install ./plugins/codestory --scope project
```

Use `claude --plugin-dir plugins/codestory` for a one-session test. Claude Code
caches installed plugins, so reinstall after changing plugin files.

## Configure MCP

If the plugin does not register MCP for you, use the portable adapter from the
installed plugin, not a CodeStory checkout path:

```json
{
  "mcpServers": {
    "codestory": {
      "command": "node",
      "args": ["./scripts/codestory-mcp.cjs"],
      "cwd": "${PLUGIN_ROOT}",
      "env": {
        "CODESTORY_PLUGIN_DATA": "/absolute/path/to/codestory-plugin-data"
      },
      "tool_timeout_sec": 300
    }
  }
}
```

If Claude does not expand `${PLUGIN_ROOT}`, set `cwd` to
`${CLAUDE_PLUGIN_ROOT}` (the installed plugin directory). Use a persistent
per-user plugin-data directory outside the repository. This server block is
host-neutral; the Claude plugin's `.mcp.json` keeps the legacy auto-discovery
shape for Claude and Codex clients that still require it.

## Verify the install

1. `claude plugin list` shows **codestory**.
2. The CodeStory MCP server is connected in a fresh session.
3. A normal repository question returns cited files and symbols.

For example:

```text
How does the configuration loader reach the runtime, and which tests exercise that path?
```

The first request may prepare the repository and retry. If MCP is unavailable,
use the CLI or inspect the source directly.

Shared first-use behavior: [User guide](README.md#first-use).

## Troubleshooting

| Symptom | Action |
| --- | --- |
| No CodeStory tools | Check that `node` is on `PATH` and the MCP server is configured |
| First tool is preparing | Retry the same tool after its returned delay |
| Installed changes do not appear | Reinstall the cached plugin and start a fresh session |

See [shared troubleshooting](troubleshooting.md) for readiness and cache
problems.

## Differences from Codex

Claude Code may require manual MCP setup. Skill availability depends on the host.
Once connected, Claude Code and Codex use the same repository preparation
and per-user retrieval server.
