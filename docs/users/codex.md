# Codex

Codex is CodeStory's reference host. The plugin supplies the MCP adapter,
grounding skill, lightweight repository hooks, and a version-matched native
CLI. Repository questions route through one multi-project MCP process; every
tool call still names its repository explicitly.

## Set up shell lookups

With the 0.18 CLI installed, run `codestory-cli setup codex` and open a fresh
session. Setup prints the callable launcher path and records it in the Codex
instructions. Run the launcher from your repository. Use `--repo` to scope
instructions to the current Git root and `--remove` at the same scope to remove
the note. The plugin below adds MCP and broader repository navigation.

### Start a question with source

When you know a Python name, include its module and class, as in
`orders.Queue.run`. That helps distinguish methods with the same name.

On macOS or Linux with the default Codex home, you can send one lookup
straight to Codex CLI. Replace the question with yours. This shares the
returned source with your configured model for this request.

```sh
q='Where does the parser handle invalid input?'
~/.codex/cs find --question "$q" --limit 6 | codex exec --sandbox read-only "$q"
```

## Requirements

- One of the [supported platform and accelerator combinations](README.md#platform-summary);
- Node.js available to the plugin adapter; and
- a fresh Codex session after installing or replacing the plugin package.

The packaged CLI contains its model and embedding engine, so normal use needs
no Docker, external embedding endpoint, model download, or Xcode toolchain.
Building CodeStory from source has separate [contributor
prerequisites](../contributors/getting-started.md#prerequisites).

## Install

1. Open Codex in the repository you want to use.
2. Type `/plugins` in the chat input.
3. Install **TheGreenCedar -> codestory**.
4. Start a fresh Codex session in that repository.

On Windows, Codex builds that expose terminal plugin management can add the
marketplace with:

```powershell
codex.cmd plugin marketplace add TheGreenCedar/AgentPluginMarketplace --ref main
```

The `/plugins` UI remains the normal install and refresh path.

### Use only the three read-only tools

To limit the plugin to `find`, `refs` and `read`, start a new Codex CLI process
on macOS or Linux with this setting.

```sh
CODESTORY_MCP_TOOL_SURFACE=lean codex
```

This leaves the default tool list in other sessions unchanged.

## Verify the install

Ask a normal code question in the fresh session:

```text
Where is configuration loaded, which modules consume it, and what tests cover that path?
```

The first request may report that CodeStory is preparing and retry the same
tool. A healthy result names repository-specific files and symbols with source
citations. You should not be asked to configure retrieval infrastructure or run
a setup command.

The shared first-use timeline, platform boundaries, and multi-repository model
are in the [user guide](README.md#first-use).

## Update

Marketplace refresh, package refresh, and host reload are separate:

1. Refresh **TheGreenCedar** in `/plugins`.
2. Refresh or reinstall **codestory** from the same screen.
3. Start a fresh Codex host session so it launches the updated adapter.

On Windows, the equivalent terminal commands are available in some builds:

```powershell
codex.cmd plugin marketplace upgrade TheGreenCedar
codex.cmd plugin add codestory@TheGreenCedar
```

The first command refreshes the catalog only. The second replaces the installed
package. A running host can continue using the previous adapter until restart.
The adapter can provision its matching signed CLI in the background and hand a
later request to that CLI without another restart.

## Troubleshooting

| Symptom | Action |
| --- | --- |
| No CodeStory tools | Confirm the plugin is installed, then start a fresh host session |
| Resources exist but CodeStory tools are hidden | Report the Codex tool-visibility problem; an unscoped resource cannot safely choose a repository |
| First request is preparing | Let the agent wait for the returned delay and retry the same tool |
| Wrong repository appears | Retry with the target repository's absolute `project` path; hooks do not route requests |
| `runtime_update.state=available` | Keep working if surfaces remain allowed; restart when `restart_recommended=true` |
| `repair_setup` | The managed CLI failed to launch or prove compatibility; follow the returned next call |
| Windows update says `Access is denied` | Close stale Codex windows using the old plugin, replace the package, and start a fresh host |

Use [shared troubleshooting](troubleshooting.md) when a tool still does not
converge. Maintainer backend evidence is in the
[CLI reference](cli-reference.md), not a normal session.

## Host boundary

Codex supplies the complete managed path. Cursor, Claude Code, and Copilot may
need manual MCP configuration and do not all provide the same hook or skill
coverage. See the [host comparison](README.md#pick-your-host).

Plugin package details: [CodeStory plugin](../../plugins/codestory/README.md).
