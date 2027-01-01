# 2. Install and first run

This chapter gets Pioneer running on any Linux machine you control (your workstation, a home server, or a remote box):
install it, install and sign in your agents, open the Editor and start your first chat. Everything installs into your
home folder and runs as your own user, with no administrator rights.

## What you need

- Linux on x86_64, with systemd user services (`systemctl --user` must answer). Containers and some ssh sessions
  have no user service manager; the installer tells you if yours hasn't.
- `curl` and `sha256sum`.
- Node.js, with `npx` on your `PATH`, only if you install the Gateway by hand and use **Claude Code** or **Codex** (the
  `pioneer` menu installer bundles Node.js for you). **Antigravity** and **OpenCode** use built-in ACP and do not need
  Node.js.
- One or more supported coding agents (**Claude Code**, **Codex**, **Antigravity**, or **OpenCode**) and an account
  for each one you use (or your own custom ACP agent).
- A browser.
- If you choose to enable local models for the memory store, the OpenMP runtime library (`libgomp`, provided by
  `libgomp1` on Debian/Ubuntu, `libgomp` on Fedora, or `gcc-libs` on Arch) if your system does not already include it.

## Install Pioneer

Run the release installer in a terminal:

```sh
curl -fsSL https://github.com/Grey-Wizard-Field-Guide/pioneer-engine/releases/latest/download/install.sh | sh
```

It checks the machine, downloads the `pioneer` menu, verifies the download against the release's checksum, installs it
at `~/.pioneer/bin/pioneer` (linked from `~/.local/bin/pioneer`) and opens it. A download that doesn't match its
checksum stops there, with nothing installed. If `~/.local/bin` isn't on your `PATH` yet, it tells you; it will be
after you log in again.

From then on, these commands are available:

| Command | What it does |
|--|--|
| `pioneer` | Opens the interactive menu (`Install`, `Open the Editor` once installed, `Settings`, `Update`, `Remove`, `Quit`). |
| `pioneer open` | Opens the Editor in your browser (`http://127.0.0.1:8700/`). |
| `pioneer --version` | Prints the installed Pioneer version. |
| `pioneer --help` | Shows command usage. |

```
 Pioneer
 0.1.4 · nothing on this machine yet

 ▸ Install   Editor, Memory store, Memory builder, or all
   Settings  ports, model services, keys, colours
   Update    to the latest release
   Remove    one part, or everything
   Quit
```

### Choose what to install

**Install** offers the parts one by one, or all together:

| In the menu | What it is |
|--|--|
| Editor | The Gateway and the Editor. This is all you need to work with agents. |
| Memory store | Where the memory keeps every conversation. |
| Memory builder | Builds searchable summaries and embeddings from what the Memory store keeps. |

The last two together are the memory, which also comes with the optional **Pioneer Model Manager** (`pioneer-models`)
for running local summary and embedding models. The Memory store and Memory builder run together on this machine or on
another machine of yours; the Gateway then finds them by address. To try Pioneer, choose **All three on this machine**,
or only **Editor** if you don't want the memory yet.

### Local models (optional)

Pioneer Engine works on day one with no extra models: it still records every chat verbatim so you can browse and read
back your full history. Turning on the optional models unlocks three concrete capabilities:

- **Summarizer:** compresses weeks of work into layered summaries so fresh chats or another agent (for example, moving
  from Claude Code to Codex) pick up your decisions in seconds instead of starting from scratch.
- **Embedder:** lets you and your agents search your whole conversation history by meaning (even without remembering
  exact words) and recall past bugs, decisions, and patterns automatically.
- **Dictation:** lets you hold `Ctrl + Space` (or click the mic) to speak long ideas, reviews, or prompts live with
  zero audio leaving your machine.
- **Local vs. your own API:** running locally through **Pioneer Model Manager** is free ($0 per token) and private on
  your own hardware; connecting your own OpenAI-compatible API takes zero local disk or RAM on thinner machines.

Pioneer Engine is open source under the Apache-2.0 license. Optional local models use permissive open licenses and
never download until you accept.

When you install the Memory store, or later in `pioneer` → **Settings › Model services › Local models**, you can turn
on the **Pioneer Model Manager**, which runs `llama.cpp`'s `llama-server` locally on `127.0.0.1:8706` (`pioneer-models`).

- It shows every license before downloading anything, with the cursor starting on **No, go back**.
- Nothing is downloaded until you choose **I accept these licences: download (~3.4 GB) and turn on**.
- Memory local models and runner (about 3.4 GB total once accepted):
  - **Runner** (`llama.cpp` `llama-server`, GPU or CPU, 29 MB, MIT)
  - **Summarizer** (`Qwen3.5 4B`, 2.7 GB, Apache-2.0)
  - **Embedder** (`Qwen3 Embedding 0.6B`, 0.6 GB, Apache-2.0)
- **Local dictation (optional):** In `pioneer` → **Settings › Model services › Dictation**, you can also turn on
  offline voice dictation using `parakeet-tdt-0.6b-v3` (~660 MB, **CC-BY-4.0**, 25 languages including English), also
  never downloaded until you accept and verified by checksum into `~/.pioneer/data/models/speech/parakeet-tdt-0.6b-v3`
  ([Settings › Dictation](11-settings.md#dictation)).
- **GPU recommendation:** For running local memory models comfortably on GPU, we suggest a minimum of an **8 GB GPU**.
  If you do not have one, choose **"Run on the CPU"**, or connect your own OpenAI-compatible API with zero local GPU
  or RAM footprint.
- Every Pioneer release archive and optional local model download is verified against its SHA-256 checksum before
  anything runs. (The exception is the Claude Code and Codex ACP adapters, which `npx` fetches from the npm registry at
  pinned versions.)
- If the Memory runner reports a missing `libgomp.so.1`, install your distribution's `libgomp` package (`libgomp1` on
  Debian/Ubuntu, `libgomp` on Fedora, `gcc-libs` on Arch) and restart `pioneer-models`. (Local dictation needs no extra
  system packages because ONNX Runtime is built into the Gateway.)

### What it asks

- **Where is your Memory store?** Asked only when it isn't on this machine. Type its address (`host:port`), or
  leave it blank to run the Editor without the memory.
- **Keep your services running after you log out?** Say yes to let your agents carry on while you're away. Linux may
  ask for your password.

The installer then downloads and checks every piece, writes your settings to `~/.pioneer/config`, starts the
services and waits for each to answer. The last screen lists every step with ✓ or ✗ and each service's address:

```
  ✓ Started
      ✓ Editor                         127.0.0.1:8700
```

**Update** moves you to a newer release, and puts the old one back if anything fails to start. **Remove** takes a
part away and asks whether to keep its data.

### Install the Gateway by hand

To install only the Gateway, without the menu, download its archive for your machine and `SHA256SUMS` from the
release's files. You also need `zstd`. In the folder you saved them to:

```sh
grep -F '  gateway-0.1.4-x86_64.tar.zst' SHA256SUMS | sha256sum -c -
mkdir -p ~/.pioneer/bin ~/.config/systemd/user
tar -I zstd -xf gateway-0.1.4-x86_64.tar.zst -C ~/.pioneer/bin
cp ~/.pioneer/bin/gateway/systemd/pioneer-gateway.service ~/.config/systemd/user/
systemctl --user daemon-reload
systemctl --user enable --now pioneer-gateway
```

The service looks for programs in `~/.pioneer/bin`, `~/.local/bin`, `/usr/local/bin`, `/usr/bin` and `/bin`, so
`npx` must be in one of them. To keep the Gateway running after you log out, run `loginctl enable-linger`. To
update, replace `~/.pioneer/bin/gateway/` with the new archive's and restart the service; your chats stay in
`~/.pioneer/data/gateway/`.

### Where things are

| Path | What it holds |
|--|--|
| `~/.pioneer/config` | Which parts are on this machine and their ports. Only you can read it. |
| `~/.pioneer/secrets` | Keys, one `NAME=value` per line. Only you can read it. |
| `~/.pioneer/agents/` | Optional drop-in `.toml` files for custom ACP agents. |
| `~/.pioneer/bin/` | The menu and the programs. The Gateway is in `~/.pioneer/bin/gateway/`. |
| `~/.pioneer/data/gateway/` | The Gateway's data: your chats, layouts and settings. |
| `~/.config/systemd/user/pioneer-*.service` | The services. The Gateway's is `pioneer-gateway`; local models run in `pioneer-models`. |

Every service listens on `127.0.0.1` only, so nothing else on your network can reach it unless you turn on
[Remote access](11-settings.md#remote-access). The rest of the settings are in [Settings](11-settings.md).

## Install and sign in your agents

Pioneer runs the agents you install, with your logins. It never installs, updates or signs in an agent. Install the
agents you want from their makers, then sign in once in a terminal:

| Agent | Command & minimum version | Sign in, once, in a terminal | Protocol & highlights |
|--|--|--|--|
| **Claude Code** | `claude` ≥ 2.1.322 | `claude`, then `/login` inside it | ACP v2: fork, rewind, steer with attachments, worktrees, images up to 10 MiB |
| **Codex** | `codex` ≥ 0.166.0 | `codex login` | ACP v2: fork, rewind, steer with attachments, worktrees, inline HTML visualizations |
| **Antigravity** | `agy` ≥ 1.5.17 | `agy acp --login` | ACP v1: steer, live sub-agents, worktrees (does not fork or rewind) |
| **OpenCode** | `opencode` ≥ 1.0.0 | `opencode auth login` | ACP v1: steer, worktrees (does not fork or rewind) |

You can also add custom ACP agents by placing drop-in `.toml` files in `~/.pioneer/agents/`.

The Gateway looks for each installed agent on your login shell's `PATH` and checks that its version is new enough.

The Gateway checks your agents and their logins when it starts. If you install or sign in to an agent while it is
running, restart it:

```sh
systemctl --user restart pioneer-gateway
```

The foot of the list shows each agent and whether it is signed in:

![Signed-in agents at the foot of the list](https://pioneer-engine.com/manual/images/02-agents-signed-in.png)

An agent that is not signed in, not installed or too old says so there, in **New chat** and in
**Settings › Harnesses**, and can't be picked for a new chat. Hover "not signed in" to see the command to run. See
[Troubleshooting](13-troubleshooting.md) for the rest.

## Open the Editor

Run `pioneer open` in a terminal, or open `http://127.0.0.1:8700/` (or `http://localhost:8700/`) directly in your
browser. You go straight into the Editor with no login token and **zero cookies**. Bookmark `http://127.0.0.1:8700/`
and open it in as many tabs and windows as you like: they all show the same chats, live.

To open a Pioneer Gateway running on another Linux machine over SSH, forward any free local port (use `8700`, or
another free port such as `8799` if `8700` is already in use on your desktop):

```sh
ssh -L 8700:127.0.0.1:8700 <your-server>
# or if 8700 is already in use locally:
ssh -L 8799:127.0.0.1:8700 <your-server>
```

Then open `http://localhost:8700/` (or `http://localhost:8799/`) in your browser. Pioneer checks `Host`, exact
same-origin `Origin`, `Sec-Fetch-Site`, and strict CSP headers so external websites cannot connect to your Gateway.

> **Security note for Pioneer 0.1.4:** Pioneer has no login (share only over a private network you trust, like
> Tailscale); OS file protection guards against stray file writes outside your project, not hostile local processes.

The **System Health dot** in the top bar is **green** when the Editor is connected to the Gateway and Memory is healthy
(or not configured), **amber** while reconnecting or when Memory is checking, paused, or has a warning, and **red**
when disconnected from the Gateway or when Memory is unreachable or has an error. Click the dot to see why and jump to
**Open Memory settings… →**; when the Gateway restarts, the page connects again by itself.

## Your first chat

1. Click **+ New chat** in the left sidebar, or press `Ctrl N`.
2. Pick a folder. The first time, choose **Browse for a folder…** and find one of your projects.
3. Pick an agent: **Claude Code**, **Codex**, **Antigravity**, or **OpenCode** (or a custom agent you added).

   ![New chat: where the agent works, and which agent](https://pioneer-engine.com/manual/images/02-new-chat.png)

4. Write what you want in the message box and press `Enter`.

Continue to [Getting started](getting-started.md) to set up a project workspace and build your first Persistent Agent, or see [Chats](03-chats.md) for everyday chat controls.
