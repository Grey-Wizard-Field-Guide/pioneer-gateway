# 13. Troubleshooting

Each section starts from what you see, then gives the likely causes in the order to check them, each with its fix.
Two things help with almost every problem: **Settings** in the Editor, which says in words why something is off,
and **the Gateway's log**.

## The Gateway's log

The Gateway runs as a systemd user service called `pioneer-gateway`. Its log is in the system journal:

```sh
journalctl --user -u pioneer-gateway -n 200     # the last 200 lines
journalctl --user -u pioneer-gateway -f         # follow it as it grows
systemctl --user status pioneer-gateway         # is it running, and since when
```

The `pioneer` menu shows its last lines too: `pioneer` › Settings › Services › Editor.

Lines start with what they are about, for example `agents:`, `mail:`, `memory:`, `sessions:`.

## Restart the Gateway

```sh
systemctl --user restart pioneer-gateway
```

or `pioneer` › Settings › Services › Editor › Restart.

What a restart does:

- **Automatic mid-turn recovery.** If a chat was in the middle of a turn when the Gateway restarted, the Gateway
  recovers its state cleanly when it comes back so your conversation history is preserved. Idle chats show as shut
  down; send a message and the chat starts again with its history.
- **Project services keep running.** The Gateway finds running services again when it starts. After a full computer
  reboot, each service follows its **On startup** choice (**Resume last known state** by default, **Always start**,
  or **Never start**; see [Project services](08-services.md#the-services-pane)).
- **Waiting mail** is delivered once its chat can take it.
- **The Editor page reconnects by itself** once the Gateway is back. If the Gateway was updated, the page reloads
  to the new version.

The Gateway reads `~/.pioneer/config` and custom agent executable settings only when it starts. Restart it after
changing them.

## The Editor doesn't open

| Cause | Fix |
|---|---|
| The Gateway isn't running | Run `systemctl --user status pioneer-gateway`. If it failed, its log says why. A mistake in `~/.pioneer/config` names the key and what it should be. Fix the file and restart. |
| Wrong address | The Editor is at `http://127.0.0.1:8700` unless `gateway.port` in `~/.pioneer/config` names another port. |
| Opened from another computer | Set `gateway.reachable = true` in `~/.pioneer/config` and restart. Use this computer's name or IP address with the port. |
| Opened through another name (a proxy in front of it) | Add the name as `host:port` in **Settings › Remote access › ALLOWED ADDRESSES** ([Settings](11-settings.md#remote-access)) and restart the Gateway. |

## Opening the Editor over SSH or from another machine

Pioneer 0.1.4 opens straight into the Editor with no pairing link and zero cookies, while still checking `Host` and
same-origin browser headers so external websites cannot connect.

| What you see | Cause | Fix |
|---|---|---|
| Local port `8700` is already in use when running `ssh -L 8700:127.0.0.1:8700 <host>` | Another program on your desktop holds `127.0.0.1:8700`. | Forward any other free local port instead, for example `ssh -L 8799:127.0.0.1:8700 <host>`, and open `http://localhost:8799/`. Pioneer accepts any loopback port over SSH tunnels. |
| "not this host's page" when opening by a hostname or reverse proxy | Non-loopback hostnames must match this machine's name or `gateway.allowed_hosts`. | Add the exact `host:port` in **Settings › Remote access › ALLOWED ADDRESSES** ([Settings](11-settings.md#remote-access)) and restart the Gateway. |
| Want to access Pioneer safely from another device | Pioneer has no login. | Use an SSH tunnel (`ssh -L ...`) or share only over a private network you trust, such as Tailscale HTTPS. |

## The dot in the top bar isn't green

The clickable **System Health dot** in the top bar (which expands into a live pill such as `1 waiting · 1 chat working`
when chats are busy) reports both the page's connection to the Gateway and Memory health. Hover it for a quick summary,
or click it to open its **System health** popover (**GATEWAY**, **MEMORY**, **ACTIVITY**, and an
**Open Memory settings… →** link).

| Dot | Means | What to do |
|---|---|---|
| **Green** (`Healthy`) | Connected to the Gateway, and Memory is healthy and caught up (or not configured). | Nothing needed. |
| **Amber** (`Reconnecting`, `Checking`, `Attention`, or Memory `Paused`) | Either the Editor is reconnecting to the Gateway, or the Gateway is connected while Memory is checking health, paused, or reporting a warning (for example, failed memory jobs, pending retries, a capture sweep warning, or storage running low or fragmented). | Click the dot to see which section is amber. If **GATEWAY** says `Reconnecting`, wait: the page retries automatically (every half second at first, up to every 10 seconds). If **MEMORY** shows a warning or `Paused`, read the issue card and click **Open Memory settings… →** to inspect **Storage health**, resume capture, or run cleanup or backups. |
| **Red** (`Disconnected` or `Error`) | Either the Editor lost its connection to the Gateway, or the Gateway is connected while the Memory service is unreachable or reporting an error (for example, a failed background pass, stuck buffer, or unreachable embedder or store). | Click the dot to see which service is red. If **GATEWAY** says `Disconnected`, check that the Gateway is running (above); the page reconnects by itself once it is back (reload only if it stays red after the Gateway is up). If **MEMORY** says `Unreachable` or `Error`, click **Open Memory settings… →** or see [Nothing is captured to the memory](#nothing-is-captured-to-the-memory). |

## An agent isn't signed in, isn't found, or is too old

Open **Settings › Harnesses** and check the agent's status. After installing, updating or signing in, click **Check
harnesses** (or restart the Gateway if you installed a new CLI).

| Agent | CLI | Sign in | Version check | Install page |
|---|---|---|---|---|
| Claude Code | `claude` | `claude`, then `/login` | `claude --version` | [Claude Code](https://code.claude.com/docs/en/setup) |
| Codex | `codex` | `codex login` | `codex --version` | [Codex](https://learn.chatgpt.com/docs/codex/cli) |
| Antigravity | `agy` | `agy acp --login` | `agy --version` | [Antigravity](https://antigravity.google/docs/getting-started?tab=cli) |
| OpenCode | `opencode` | `opencode auth login` | `opencode --version` | [OpenCode](https://opencode.ai) |

| Status shown | Cause | Fix |
|---|---|---|
| Sign in required | The agent has no login on this computer (or in its isolated Pioneer folder). | Run its sign-in command from the table above, then click **Check harnesses**. |
| Not installed | The Gateway didn't find the CLI on your login shell's `PATH` when it started. | Install it from its maker's page above, then restart the Gateway. |
| Older than supported | The installed CLI is older than this release of Pioneer requires. | Update it the way you installed it, check with `<cli> --version`, then restart the Gateway. |
| Disabled | Its **Enabled** switch is off. | Turn **Enabled** back on in **Settings › Harnesses**. |

Pioneer never installs, updates or signs in an agent. Unless you switch an agent's **Folder** to **Isolated (Pioneer
only)** under **Settings › Harnesses › Details**, each agent keeps its login in its own files, shared with every other
program on this computer that uses it.

If an agent is installed outside your login shell's `PATH`, see
[Custom agent executables](11-settings.md#custom-agent-executables).

## A chat won't start

| Cause | Fix |
|---|---|
| The agent isn't ready | Check its card in **Settings › Harnesses** (above). |
| The conversation is open in another program | One conversation runs in one place at a time, so the Editor won't open a conversation that is actively running in a terminal or another editor. In the list's **Recent** tab such a conversation has a green pulsing dot and "Still running elsewhere". Close it there, then start it here. |
| The agent refused | The reason the agent gave is in the Gateway's log (`journalctl --user -u pioneer-gateway -n 200`), around the time you tried. |

## OS file protection and Permission denied

OS file protection is optional and off by default in Pioneer 0.1.4. When OS file protection is enabled in
[Settings › Permissions](11-settings.md#permissions), Pioneer confines enabled agents and project services with Linux
Landlock and a filtered `xdg-dbus-proxy` session bus.

| What you see | Cause | Fix |
|---|---|---|
| `Permission denied` on a non-secret folder outside the project (e.g. an app config folder or sibling repo) | When OS file protection is enabled, each chat is scoped to its project folder until you grant an exception. | Click **Save & restart** on the folder-exception card Pioneer shows in the chat or **Approval Tray**, or add the path under **Settings › Permissions › FOLDER EXCEPTIONS** (**R**/**W**/**X**). Restart any already-open chats that need the new access. |
| `Permission denied` on `~/.ssh`, `~/.aws`, `~/.gnupg`, `~/.pioneer/secrets`, or Gateway state | When OS file protection is enabled, protected secret folders are blocked automatically and cannot be added as exceptions. | Run commands that need those credentials directly in your own terminal rather than pasting private keys into chat. |
| An agent asks to run a command via `host_exec` | The command needs to run directly on the host outside OS file protection. | Review the command and approve or deny it in the chat or the **Approval Tray**. `host_exec` always requires manual approval. |
| `sudo: a terminal is required to read the password` on Ubuntu or Debian | On Ubuntu and Debian (where `/bin/sh` is `dash`), approving a `sudo` command with a password on the host-command approval card fails. | Run the `sudo` command directly in your own terminal instead. |
| An agent reports a desktop keyring or D-Bus error | When OS file protection is enabled and the `xdg-dbus-proxy` package is installed, Pioneer filters the session bus so only the keyring interface is reachable. | Make sure the `xdg-dbus-proxy` package is installed and your desktop keyring is unlocked, then check **Settings › Permissions** for any OS file protection warning. |

## A link doesn't open, or opens in the wrong place

| What happens | Cause | Fix |
|---|---|---|
| A web link opens in a browser tab, not the Browser pane | The site refuses to be shown inside another page, or its domain is on **Settings › Chat › Open in their own tab**. | Remove the domain from that list to open it in the Browser pane. A site that refuses can only open in a tab. |
| Nothing happens on a link meant for a browser tab | The browser blocks pop-ups from the Editor. | Allow pop-ups for the Editor's address. |
| A link doesn't change a Browser pane | The pane is locked. | Unlock it, or use the pane the link opened instead. |
| A page Codex showed doesn't open; its chip says "outside this chat's folder" | **Pages outside the chat's folder** (**Settings › Harnesses › Codex › Details**) holds it back. | Choose another option there ([Harnesses](11-settings.md#harnesses)). |
| A page's chip says "file not found" | The file no longer exists. | None |

`Ctrl`-click opens any web link in a browser tab. `Alt`-click opens a file link in your own editor.

## A project service won't start

| The Editor or the agent says | Cause | Fix |
|---|---|---|
| this chat is on no project's list | Services belong to a project. | Add the chat to a project, then ask again. |
| its port … is held by something else now | Another program took the service's port while it was stopped. | Stop that program, or ask the agent to start the service again so it gets another port. |
| port … was not given … it has … | The agent asked for a port outside the project's range, or one in use. | Nothing: the service got another port, named in the answer. |
| no free port is left in the project's range | Every port of the project's range is taken. | Give it more: **Change** in the Services pane, add a block, for example `8440-8459, 8480-8499`. |
| the services pool (…) has no block left for this project | Every block of the pool is given out. | Make the pool larger with `gateway.service_ports` in `~/.pioneer/config` and restart the Gateway, or remove services you no longer need. |
| exited *n* | The server ended by itself. | Open its row: the log usually says why. |
| still starting | The port did not answer within a minute. | Check the log; some servers take longer. |

If no service starts at all, check that `systemctl --user` works for your user.

## Mail doesn't arrive

| What you see | Cause | Fix |
|---|---|---|
| A dim envelope on the receiving chat, or `mail_send` says the session has no assigned mailbox | The chat has no mailbox yet. | Click the chat's mail button (dim envelope) to give it a mailbox, then call `mail_send` again. |
| **Settings › Messaging** says **Message delivery: Paused**, or `mail_send` says delivery is disabled | Delivery is paused (see **Delivery note** under **Technical details**). | Fix what **Delivery note** names. The Gateway-owned mailbox folder is `gateway.mailbox` in `~/.pioneer/config`; restart after changing it. |
| `mail_send` says the recipient mailbox is not registered or is paused | No active chat holds that mailbox slug (or it is paused). | Have the agent call `mail_list` to see active mailbox slugs, or give the receiving chat a mailbox from its mail icon. |
| A bounce note was returned to the sender's mailbox | An owner-written file dropped directly into the mailbox folder was missing a valid `from:` header or targeted an unheld `to-<name>/` folder. | Have agents send through `mail_send` instead of writing files on disk; for manual owner files, verify `from:` and `to:` name active mailboxes. |
| Nothing in the mail view's **In** tab | The message wasn't sent through `mail_send` (or a manual file isn't a `.md` file in `to-<name>/`). | Have the sending agent use `mail_send` (agents do not have raw disk access to the Gateway-owned mailbox folder). |
| "waiting: project not open" | The chat is shut down and its project isn't open. | Open the chat's project tab. |
| "waiting: archived" | The chat is archived. | Restore it. |
| "waiting: open in …" | The conversation runs in another program. | Close it there. |
| "waiting: could not start: …" | The chat failed to start. | Fix the reason given (see [A chat won't start](#a-chat-wont-start)). The Gateway tries again on its own; start the chat yourself to try at once. |
| "before the mailbox" | It was in the folder before the chat had its mailbox. | Write it again as a new file. |
| "read", but you sent it again | A file goes in once. Editing it changes nothing. | Write a new file with a new name. |

## Nothing is captured to the memory

Open **Settings › Memory** and check **Status**, then expand **Technical details**:

| Status / detail | Fix |
|---|---|
| **Paused** (`Capture` switch is off) | Expand **Technical details** and turn **Capture** back on. |
| **Not configured** (`~/.pioneer/config` names no Memory store) | Add `datalake.address` (or `datalake.here = true`) in `~/.pioneer/config` and restart the Gateway. |
| Missing `dt` memory client | Install the Memory store's `dt` client (`~/.pioneer/bin/dt`). What wasn't sent is caught at the next ten-minute sweep. |

**Waiting to be sent** (inside **Technical details**) lists sends that haven't got in yet; they are retried
automatically. A chat you had a moment ago can take a while to show blocks in the Session viewer: summarizing it is
up to the Memory builder.

## Local models or Pioneer Model Manager won't start

Local models for Memory run through `pioneer-models` on `127.0.0.1:8706`
([Local models](10-memory.md#local-models-pioneer-model-manager)).

| What you see | Cause | Fix |
|---|---|---|
| `libgomp.so.1: cannot open shared object file` | The system OpenMP runtime library isn't installed. | Install it for your distribution: Debian/Ubuntu `sudo apt install libgomp1`, Fedora `sudo dnf install libgomp`, Arch `sudo pacman -S gcc-libs`. |
| Out of VRAM, GPU error, or no supported GPU | Local memory models suggest a minimum of an **8 GB GPU** (measured up to ~6.0 GiB VRAM on a 12 GB NVIDIA RTX 3080 with long summaries). | Open `pioneer` › Settings › Model services › Local models and choose **"Run on the CPU"** (slower summaries, ~6 GB RAM), or connect an OpenAI-compatible API with zero local GPU/RAM footprint. |
| Summarizer or embedder unreachable on port `8706` | The `pioneer-models` user service isn't running or failed to start. | Check `pioneer` › Settings › Model services › Local models, `systemctl --user status pioneer-models`, and `journalctl --user -u pioneer-models -n 100`. |

## Dictation doesn't work

Browsers require a microphone, your permission, and a secure page. `http://127.0.0.1:8700` (or `localhost`) counts as
secure; opening the Editor from another machine over plain `http://<name>:8700` blocks the microphone, so use HTTPS
(such as Tailscale's certificate) for dictation over a tailnet.

| What you see | Cause | Fix |
|---|---|---|
| Microphone blocked when opening the Editor from another machine | Plain `http://<name>:8700` is not a secure browser context, so the browser blocks microphone access. | Open the Editor over HTTPS (for example via Tailscale's HTTPS certificate) when dictating over a tailnet, or use `http://127.0.0.1:8700` / `localhost` on the local machine. |
| **Speech engine** is **Off**, or **Status** says not configured | No speech engine is configured yet. | Run `pioneer` → **`Settings › Model services › Dictation`** and choose **Run it on this machine (Parakeet)** or **Use your own speech service**. The Gateway reads `[dictation]` on startup so **Settings › Dictation** shows **Ready** with no extra browser steps. Or configure **Local** / **Remote API** in **Settings › Dictation**, click **Save**, then **Allow**. |
| Local model folder error or missing files | The **Model folder** (default `~/.pioneer/data/models/speech/parakeet-tdt-0.6b-v3`) is missing expected Parakeet TDT files. | Check that the folder contains `vocab.txt` and either quantized (`encoder-model.int8.onnx`, `decoder_joint-model.int8.onnx`) or full-precision (`encoder-model.onnx`, `decoder_joint-model.onnx`) Parakeet TDT files, or re-run `pioneer` → **`Settings › Model services › Dictation`** → **Run it on this machine (Parakeet)** to verify checksums and re-download. |
| Brief ~1 second pause on first dictation after being idle | Expected: to save RAM (~1.4 GB active down to ~85 MB idle), the local Parakeet model automatically unloads after 30 minutes idle (`1800` s) and reloads in ~1 second on next use. | Nothing to fix. To keep the model loaded continuously, set `idle_secs = 0` under `[dictation]` in `~/.pioneer/config` (or `PIONEER_CHAT_SPEECH_IDLE_SECS=0`) and restart the Gateway. |
| The microphone does nothing | The browser isn't allowed to use it, or no microphone is connected. | Allow the microphone in the browser's prompt or its site settings and check that your microphone is connected. |
| Shortcut or `Space` does not start dictation | **Voice dictation** or **Hold Space to talk** is off, or the browser/desktop claims the shortcut. | Check **Settings › Dictation**: turn **Voice dictation** on, check **Hold Space to talk** (`Shift + Space` still scrolls), or click **Change shortcut…** to pick another preset (`Ctrl + Space`, `Alt + Space`, `Right Alt`). |

## No notifications

In-app approval requests always appear in the **Approval Tray**. For desktop notifications when Pioneer is in the
background, open **Settings › Notifications**:

| Cause | Fix |
|---|---|
| **Permission** says **Not asked** or **Blocked** | Click **Allow notifications** (or allow notifications in your browser's site settings), then click **Send test** to confirm. |
| You were looking at the Editor | Desktop alerts fire only when Pioneer is in the background. |
| The kind is off | Turn **Needs your input** or **Reply finished** back on. |
