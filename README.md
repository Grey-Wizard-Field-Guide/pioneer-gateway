# Pioneer Gateway

The browser Editor and local background service for [Pioneer Engine](https://github.com/Grey-Wizard-Field-Guide/pioneer-engine) `0.1.4`. Run multiple AI coding agents side by side in separate project folders, manage registered agents in the Agent Roster, back up your local Memory, watch every file edit and command in real time, and keep sessions alive after you close the browser.

![The Pioneer Engine workspace: a chat with a coding agent beside the project's files and a formatted README](https://pioneer-engine.com/manual/images/04-split.png)

[Website](https://pioneer-engine.com) · [Manual](https://pioneer-engine.com/manual/) · [Latest Release](https://github.com/Grey-Wizard-Field-Guide/pioneer-engine/releases/latest) · [Install via pioneer-engine](https://github.com/Grey-Wizard-Field-Guide/pioneer-engine)

## How It Works

| Part | What it does | Where it runs |
| --- | --- | --- |
| **Editor** | Browser workspace for your chats, panes, files, and settings | Any browser tab; every tab and window shows the same live sessions |
| **Background service (Gateway)** | Launches your agents, keeps chat state and layout, delivers messages between chats, and runs your projects' background servers | Your Linux machine (`127.0.0.1:8700`) under your own user account |

Closing your browser stops nothing. The background service keeps your agents running, and reopening the Editor brings everything back where you left it.

## Supported Agents

Pioneer Gateway includes no AI model. It runs the coding agents you already install and pay for under your own accounts:

| Agent | Provider | Command | Minimum version |
| --- | --- | --- | --- |
| Claude Code | Anthropic | `claude` | `2.1.322` |
| Codex | OpenAI | `codex` | `0.166.0` |
| Antigravity | Google | `agy` | `1.5.17` |
| OpenCode | OpenCode | `opencode` | `1.0.0` |

- **Session features:** Claude Code and Codex support forking, rewinding, and mid-turn attachments; Antigravity and OpenCode do not.
- **Projects, Agent Roster, and Memory Backup:** Workspaces organize around named Projects (starting with a normal editable **Default** project on fresh installs), the **Agent Roster** pane manages reusable agents (including **Convert to Agent**, **Roll**, and **Roll from Harness**), and **Settings > Memory** provides built-in Memory backup, verification, and storage health.
- **Your own installs:** Pioneer never installs, updates, or signs in to agents for you. See [The agents you bring](manual/01-what-pioneer-is.md#the-agents-you-bring).
- **Custom agents:** You can add other compatible agents as `.toml` files in `~/.pioneer/agents/` (see [Adding a custom agent](manual/11-settings.md#adding-a-custom-acp-agent)).

## Install

Install through [pioneer-engine](https://github.com/Grey-Wizard-Field-Guide/pioneer-engine)'s 1-line Linux installer. Requires **Ubuntu 24.04, Debian 13, Fedora 40, or newer** (Linux x86_64).

## Opening the Editor

Open `http://127.0.0.1:8700` on the same machine, or run `pioneer open`.

> **Security notice:** Pioneer has no login. Anyone who can use this computer can open your Editor. It listens on `127.0.0.1` only until you enable **Reachable from your other machines** (off by default). With that switch on, anyone on a network that can reach the port can run agents and commands as your user. Use it only on a private network you trust, such as a personal Tailscale network, and never on public Wi-Fi.
>
> **Folder protection & mailboxes:** Folder protection is opt-in under **Settings > Permissions** (off by default). Agent-to-agent mailboxes are Gateway-owned storage accessed via Pioneer's `mail_send` and `mail_list` tools; keep `~/.pioneer/data/mailbox` private to your user (when folder protection is enabled, agents are blocked from reading or writing the mailbox directory directly).

To open the Editor from another computer over SSH, forward a local port:

```sh
ssh -L 8799:127.0.0.1:8700 <host>
# Then open http://127.0.0.1:8799
```

## Documentation

- Read the 13-chapter manual in [`manual/`](manual/README.md) or illustrated online at [pioneer-engine.com/manual](https://pioneer-engine.com/manual/).
- Companion agent skill: [`manual/skill/using-pioneer/SKILL.md`](manual/skill/using-pioneer/SKILL.md) (`using-pioneer`).

<details>
<summary><strong>Technical details: standalone binary, Linux requirements, protocol adapters, and building from source</strong></summary>

### Platform and running standalone

- Requires Linux x86_64 with glibc 2.39+.
- Most users install through Pioneer Engine for background service setup and `pioneer open`. To run the Gateway binary (`agent-chat-host`) directly from a release archive or source build, start `agent-chat-host` (optionally passing `--port`) and visit `http://127.0.0.1:8700`. See [Install the Gateway by hand](manual/02-install-and-first-run.md#install-the-gateway-by-hand).

### Linux file protection details

- Folder protection under **Settings > Permissions** uses Linux Landlock. Install `xdg-dbus-proxy` if an agent signs in through your desktop keyring. Full desktop-bus blocking requires Landlock ABI 9+ (Linux 7+); older kernels remove the bus address from the agent's environment only.

### Agent protocol adapters

Under the hood, the Gateway connects to agents over the [Agent Client Protocol](https://agentclientprotocol.com/) (ACP): Antigravity and OpenCode speak it natively, while Claude Code and Codex connect through pinned adapters (`@agentclientprotocol/claude-agent-acp`, `@agentclientprotocol/codex-acp`).

### Build from source

```sh
cargo test --locked -p wire -p host -p agents -p agent-types -p agent-slots -p agent-claude -p agent-codex -p agent-harness
cargo test --locked -p chat --lib
cargo build --release --locked -p host --bin agent-chat-host
```

</details>

## Pioneer Engine Repositories

Pioneer Engine `0.1.4` consists of four Apache-2.0 repositories:

| Repository | Role |
| --- | --- |
| [pioneer-engine](https://github.com/Grey-Wizard-Field-Guide/pioneer-engine) | Front door: 1-line installer, `pioneer` setup menu, and unified releases |
| [pioneer-gateway](https://github.com/Grey-Wizard-Field-Guide/pioneer-gateway) *(this repo)* | Browser Editor and local background service for running coding agents side by side |
| [pioneer-memory](https://github.com/Grey-Wizard-Field-Guide/pioneer-memory) | Local Memory store, Memory builder, and `dt` memory client |
| [pioneer-modelmanager](https://github.com/Grey-Wizard-Field-Guide/pioneer-modelmanager) | Optional local model runner for summaries, search, and voice dictation |

## License

Apache-2.0 ([`LICENSE`](LICENSE)). Third-party notices: [`NOTICE`](NOTICE), [`THIRD-PARTY.md`](THIRD-PARTY.md), and the notices bundled in each release archive.
