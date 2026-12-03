# Install the workflow plugins

Replace `<owner/repo>` with the repository containing this marketplace. Choose the instructions for each host you use.

## Claude Code

```sh
claude plugin marketplace add <owner/repo>
claude plugin install agent-workflow-kit@agent-workflow-kit
claude plugin install worker-panel@agent-workflow-kit
```

Run `/reload-plugins` in Claude Code. Invoke the skill as `/agent-workflow-kit:worker-panel`. The separate `worker-panel` mod requires Claude Code v2.1.287 or newer and provides `/workers`.

## Codex

```sh
codex plugin marketplace add <owner/repo>
```

Open `/plugins`, select **Agent Workflow Kit**, and install it. Start a new Codex session to load the worker-panel skill.

## Install the Claude and Codex runtime

From the kit repository, run the following commands with the kit executables together in the same directory and `wf` on your PATH. Select `claude` or `codex` in place of `both` for a single host.

```sh
wf build
wf install --tool both --content plugin
```

On Windows, invoke the release or repository build of `wf.exe` for install and uninstall so the installed executable can be updated.

This installs the agents, general workflow rules, presets, executables and bridge, and configures hooks and MCP. Open `/hooks` in Codex to review and trust the installed hooks. The marketplaces supply the worker-panel skill and the Claude worker panel.

The Windows `install.ps1` bootstrap uses the CLI's default on a fresh installation. For a marketplace setup, select `--content plugin` with the command above. Subsequent installs remember the selection for each host. To switch an existing files installation, use the same command. It retires the managed skill files and panel copy using their install records. Remove a manually added worker-panel path from `CLAUDE_CODE_PLUGIN_DIRS` if you previously configured it yourself.

Installing `--content files` alongside an enabled skills plugin exposes duplicate skills. To return to file installation, disable the marketplace plugins for that host, then run `wf install --tool <host> --content files`.

## Regenerate the packages

After changing skill sources or render terms, run `wf plugins` in the repository. Commit the generated packages under `marketplace/` and both marketplace indexes. Use `wf plugins --check` to list differences without writing files. Exit code 1 signals drift.
