# 11. Settings

Settings is a pane, opened beside your chat. Click **Settings** in the top bar or press `Ctrl ,`. If Settings is
already open in the tab, the same pane comes forward rather than a second one.

The left navigation lists the sections in order:

- **Primary:** **Harnesses**, **Agents**, **Folders**, **Permissions**, **Appearance**, **Message display**, **Chat**,
  **Privacy mode**, **Dictation**, **Notifications**, **Keyboard**.
- **ADVANCED:** **Memory**, **Messaging** (shown once you have at least one mailbox or a custom mailbox folder
  configured), **Remote access**, **Prototypes**.
- **Bottom:** **About**.

**Search settings** at the top finds any setting by what it does, in every section, and says where it applies.
Click a result to go to it.

Most changes take effect at once and are kept by the Gateway, so they survive a reload and a restart. Nothing in
Settings restarts the Gateway or stops a chat. Three kinds of change are different:

- **Changes that wait for Allow.** Where speech goes (**Dictation**), revoking an approval (**Permissions**), and
  allowed addresses (**Remote access**) are never changed by an Editor message or web page without you. Every open
  Editor asks "Allow this change?". The change is made only when you click **Allow**. **Refuse** drops it, and an
  unanswered change expires after five minutes. *(Note: when **OS file protection** is off, which is the default in
  0.1.4, an agent runs as your user account and can reach files you can; turn on **OS file protection** in
  [Permissions](#permissions) if you want OS-level confinement.)*
- **Changes that apply to new or restarted chats.** Turning **OS file protection** on, adding a folder exception, or
  changing hardware device access applies to chats started or restarted after the change. Restart open chats to cover
  them.
- **One setting waits for a restart.** Allowed addresses in **Remote access** are read when the Gateway starts, so
  a change to them takes effect at its next restart.

**Two scopes.** Most settings are app-wide. Some can also be set for one folder, in **Folders**: a folder's own
value wins in that folder and in the folders inside it, unless a folder closer in sets its own. A value a folder
sets for itself has a blue mark; otherwise the row says "from app-wide".

## Harnesses

![Settings › Harnesses: built-in harnesses, status, login mode, enabled switches and Check harnesses](https://pioneer-engine.com/manual/images/11-settings-harnesses.png)

Pioneer comes with four built-in agents (**Claude Code**, **Codex**, **Antigravity** and **OpenCode**) and also
loads drop-in `.toml` agent manifests from `~/.pioneer/agents/`.

Click **Check harnesses** at the top of the section to re-check which agents are installed, their versions and
their sign-in status.

One card per agent:

- **Status**: **Ready**, **Sign in required** (with the command to sign in), **Not installed**, **Disabled**, or a
  version notice if the installed CLI is older than this release supports. What to do about each is in
  [Troubleshooting](13-troubleshooting.md#an-agent-isnt-signed-in-isnt-found-or-is-too-old).
- **Enabled**: turns the agent on or off in **New chat**. Its chats already running keep running. Default: on.
- **Start mode**: the mode new chats start in (**Default (<mode>)** until you pick one). Picking a bypass or
  auto-approve mode shows an inline amber shield warning tooltip explaining the risk. A folder can set its own
  start mode, which wins there.
- **Details** (expandable):
  - **Adapter**: the adapter or built-in server the Gateway talks to, with a live **ACP v2** or **ACP v1** protocol
    badge.
  - **Capabilities**: what this agent supports here (signing in, past conversations, sub-agents, steering during a
    turn, approvals, media, memory).
  - **Folder**: **System default** (shares the agent's own login, settings and history with the rest of this
    computer) or **Isolated (Pioneer only)** (keeps a separate Pioneer-only folder for this agent).
  - **Pages outside the chat's folder** *(Codex only)*: controls which HTML pages Codex names outside the chat's
    folder may open in a pane beside the chat.

The four choices for Codex's **Pages outside the chat's folder**:

| Choice | Opens |
|---|---|
| Only this chat's folder | Only pages inside the chat's folder. A page anywhere else keeps its chip, marked "outside this chat's folder". |
| Pages Codex named in that chat *(default)* | HTML pages Codex named in that chat: 2 MB or less, in your home folder, not in a hidden folder (except Codex's own `~/.codex/visualizations`), with no link leading out. |
| Folders on my allowed list | Pages under the folders you add below the choices. |
| Any HTML page Codex names | Any HTML page Codex names, 2 MB or less. |

A page inside the chat's folder always opens.

**NEW CHAT DEFAULTS** at the bottom sets the default **Model** and **Effort** each agent's new chats start with.
Leaving either on **Agent default** uses the agent's own default. The choices appear once one of the agent's chats has
run on this computer. You can override both per chat at any time from the message box.

| Setting | Default |
|---|---|
| Enabled | on |
| Start mode | Default (<mode>) |
| Folder | System default |
| Model | Agent default |
| Effort | Agent default |

### Adding a custom ACP agent

You can add any other [Agent Client Protocol](https://agentclientprotocol.com/) (ACP) agent without rebuilding Pioneer. Put a `.toml` file in `~/.pioneer/agents/` (one file per agent; you can also point `PIONEER_AGENTS_DIR` at another folder) and restart the Gateway (`systemctl --user restart pioneer-gateway`).

A minimal manifest needs an `id` and a `[launch]` table (`program` on your `PATH`, plus the `argv` that starts its ACP server):

```toml
id = "my-agent"

[look]
name = "My Agent"
short = "my-agent"

[launch]
program = "my-agent"
argv = ["my-agent", "acp"]

[acp]
protocol = "auto" # "auto", "v2", or "v1"

[auth]
what = "My Agent login"
how = "my-agent login"

[footprint]
# Relative paths under your home folder this agent needs to read/write if OS file protection is enabled.
home_rw = [".config/my-agent"]
```

Save the file, restart the Gateway, and open **Settings › Harnesses** (or click **Check harnesses**). The new agent appears alongside the four built-in agents and in **New chat**.

## Agents (Agent Roster and Roll)

![Settings › Agents: Roll briefing depth, Token Max ceiling, archive defaults and Open Agent Roster pane button](https://pioneer-engine.com/manual/images/11-settings-agents.png)

**Settings › Agents** configures defaults for **Roll** (starting briefing depth: **Light**, **Balanced** or **Deep**;
**Token Max** hard ceiling from 4,000 to 128,000 tokens; including unsummarized messages; and moving the old session to
Archive after Roll). Click **Open Agent Roster pane** here, or open **Agent Roster** from the sidebar, an empty pane's
chooser, or a pane's **⋯** menu (**Change to Agent Roster** / **Open Agent Roster to the right**).

Each Registered Agent carries a name, role, core mission, standing rules, target harness and model, working folder,
project, and optional mailbox (including merged alias mailboxes that forward into the active chat):

- **+ New Agent** creates a registered agent directly in the Agent Roster pane.
- **Convert to Agent…** (in any unregistered chat's **⋯** menu) turns an existing Pioneer chat into a Registered Agent
  with optional per-field AI drafting for Role, Mission, and Standing Rules when a summarizer model is configured.
- **Roll agents** (in a Registered Agent's chat **⋯** menu) or **Roll** (in the Agent Roster) starts a fresh session
  for the same agent with a carried-over memory handoff while keeping its mailbox ownership continuous and archiving
  the previous chat.
- **Roll from Harness** (in the Agent Roster pane) browses read-only external conversations from Claude Code, Codex,
  Antigravity, or OpenCode so you can roll one into a new Pioneer Registered Agent without modifying the external
  harness's files.
- **Retire / Restore** pauses mail delivery to a retired agent while keeping its address reserved until you restore or
  delete it.

For the full step-by-step walkthrough of building and rolling Persistent Agents, see [Getting started](getting-started.md).

## Folders

![Settings › Folders: master-detail view with folder list, start modes, uncommitted changes, permissions, folding, hardware devices and projects](https://pioneer-engine.com/manual/images/11-settings-folders.png)

**Folders** uses a master-detail layout. The left column has two tabs (**Folders** and **Projects**) plus a
**Filter folders…** box, grouped into **THIS TAB** and **ALL FOLDERS**. Pick a folder on the left to edit its own
settings on the right:

- **Header actions**: the folder's name, path and branch, plus **Open Git**, **New chat here** and **Remove**
  (takes it off the sidebar list; no conversation is touched).
- **DEFAULT MODE FOR NEW CHATS**: per-agent start mode overrides for this folder. Each row says whether it is set
  here, comes from a surrounding folder, or comes from app-wide.
- **UNCOMMITTED CHANGES**: **Git tab warning** thresholds: how many minutes with uncommitted changes before the
  folder's check-in mark turns amber, then red. **Save** keeps them for this folder; **Use app-wide** drops this
  folder's own.
- **PERMISSIONS FOR THIS FOLDER**: folder-scoped exceptions and approvals that apply here, managed centrally in
  [Settings › Permissions](#permissions).
- **FOLDING HERE**: how sub-agents and tool cards fold in this folder (see [Message display](#message-display)).
  **Use app-wide** drops this folder's own.
- **HARDWARE DEVICES HERE**: per-folder access toggles for **GPU**, **Audio** and **Camera** (applies to new or
  restarted chats in this folder).
- **PROJECTS**: the projects that hold this folder, each with **Edit project…**.

Switch to the **Projects** tab on the left to see every project, its folders and **Edit project…**.

## Permissions

![Settings › Permissions: OS file protection, hardware device access, approval tiers, folder exceptions, application grants and protected local services](https://pioneer-engine.com/manual/images/11-settings-permissions.png)

Pioneer separates permissions into two layers:

1. **OS file protection (optional, off by default in Pioneer 0.1.4).** Turn it on with the master **OS file
   protection** toggle at the top, and toggle individual agents underneath. Turning OS file protection on, or adding a
   folder exception, applies to chats started or restarted after the change; restart open chats to cover them. When OS
   file protection is enabled, Linux **Landlock** filesystem rules confine each enabled agent to its project folder and
   the folder exceptions you explicitly allow. When `xdg-dbus-proxy` is installed, Pioneer routes
   `DBUS_SESSION_BUS_ADDRESS` through a filtered keyring-only proxy; kernel-level blocking of direct AF_UNIX session
   D-Bus connections requires Landlock ABI v9+ (Linux 7.x) or Bubblewrap (`bwrap`), while older kernels (`< ABI 9`,
   such as Ubuntu 24.04 or Debian 13) enforce filesystem boundaries only. Protected secret directories (`~/.ssh`,
   `~/.aws`, `~/.gnupg`, `~/.config/{gh,gcloud,rclone,sops}`, `~/.pioneer/secrets`, and Pioneer data/state folders) are
   blocked automatically. Project services are confined automatically whenever a supported OS sandbox backend is
   available on the machine. Note: Pioneer has no login (share only over a private network you trust, like Tailscale);
   OS file protection guards against stray file writes outside your project, not hostile local processes.
2. **Approvals and policy.** Controls what an agent may run automatically, what asks you first, and what always
   requires manual approval.

Sections on this page:

- **HARDWARE DEVICE ACCESS**: app-wide toggles for **GPU**, **Audio** and **Camera** access (can be overridden per
  folder in [Settings › Folders](#folders)).
- **HOW APPROVALS WORK**: summarizes the three approval tiers:
  - **Automatic in project**: reads and edits inside the project folder, plus workspace shell commands when **OS file
    protection** is turned on. When OS file protection is off, shell commands default to your agent's normal approval
    prompts (or your saved **Application Grants** / **Accept all**) rather than auto-running unguarded.
  - **Requires approval**: actions that pause for a one-time or reusable approval.
  - **Always requires manual approval**: sensitive actions, such as `host_exec` (a direct host command outside OS
    file protection), that never run automatically.
- **Safe reads inside projects**: lets agents read files inside the project folder without extra prompts.
- **FOLDER EXCEPTIONS**: grant explicit **R** (read), **W** (write) or **X** (execute) permissions to folders
  outside a project, either for one project or globally. Click **Pick folder…** to add one, **Make global** to
  promote a project-only exception, or **Remove** to take it away. When OS file protection is enabled and an agent hits
  `Permission denied` on a non-secret outside folder, Pioneer also offers a 1-click **Save & restart** folder-exception
  card right in the chat and in the **Approval Tray**.
- **APPLICATION GRANTS**: every reusable "always" approval you have given an agent, filterable by agent, by
  **Allowed** or **Rejected**, and by folder. **Revoke** asks you to **Allow** the change; the agent asks again
  next time. (Codex stores its rules in its own rules file across all folders; Claude Code stores them per folder.
  Revoking one here revokes it for every program on this computer that uses that agent.)
- **PROTECTED LOCAL SERVICES**: commands that would change a protected local service are held for your approval. This
  is a command-approval guard, not a network block.

## Appearance

![Settings › Appearance: dark and light color palettes, text sizes, layout options and live preview](https://pioneer-engine.com/manual/images/11-settings-appearance.png)

**Appearance** includes **20 standard developer color palettes**:

- **COLOR PALETTE · DARK (14)**: **Pioneer Dark** *(default)*, Tokyo Night Storm, Catppuccin Mocha, Catppuccin
  Macchiato, Gruvbox Dark, Nord, Dracula, One Dark Pro, Solarized Dark, Rosé Pine, Kanagawa, Everforest Dark,
  Noctis, High-Contrast Dark.
- **COLOR PALETTE · LIGHT (6)**: **Pioneer Light**, Catppuccin Latte, Solarized Light, Gruvbox Light, Rosé Pine
  Dawn, GitHub Light.

| Group | Setting | What it changes | Choices | Default |
|---|---|---|---|---|
| **TEXT SIZE** | Interface | Text size of menus, lists and headers | 10 to 22 px, in steps of 0.5 | 13 px |
| **TEXT SIZE** | Chat text | Text size of replies, your messages and thinking | 10 to 22 px | 13 px |
| **TEXT SIZE** | Code | Text size of code, tool output and the Code view | 10 to 22 px | 11.5 px |
| **LAYOUT** | Density | How much space rows take | Comfortable, Compact | Comfortable |
| **LAYOUT** | Reply width (characters) | How wide prose in a reply runs; code, tables, diffs and output use the pane's width | 80, 100, 120, Pane | 120 |
| **LAYOUT** | Panel Top Session Title | Places each chat pane's title on its own line at the top of its header above the controls | on, off | on |

`Ctrl +`, `Ctrl −` and `Ctrl 0` make all three text sizes larger, smaller, or put them back. **Usual sizes** does
the same as `Ctrl 0`. The browser's own zoom is separate. **PREVIEW** at the bottom shows a sample reply drawn
with your current settings.

## Message display

How the thread folds things away when they finish.

![Settings › Message display: sub-agents, tool cards, thinking, long output, remembering open state and folder overrides](https://pioneer-engine.com/manual/images/11-settings-message-display.png)

| Setting | What it does | Choices | Default |
|---|---|---|---|
| Sub-agents, when they finish | A sub-agent's branch in the thread | Fold, Keep open | Fold |
| Tool cards, when they finish | An edit's or a command's card | Fold, Keep open | Keep open |
| Thinking | The agent's thinking | Folded, Open | Folded |
| Long output | When a long output folds | Over 8 KB (then it shows 40 lines), or Beyond a line count (you give the number) | Over 8 KB |
| Remember what I open or close | What you open or close by hand is kept per chat, in this browser | on, off | on |

Under **THIS FOLDER**, sub-agents and tool cards can be overridden for one folder. A fold you make by hand always
wins.

## Chat

![Settings › Chat: check-in thresholds, idle shutdown and links opening in their own tab](https://pioneer-engine.com/manual/images/11-settings-chat.png)

| Setting | What it does | Default |
|---|---|---|
| Check-in thresholds new folders take | Minutes with uncommitted changes before a folder's check-in mark turns amber, then red. Red is never below amber. A folder can set its own. | amber 60, red 240 |
| Shut down idle chats | Chats left truly idle shut down by themselves after the minutes you set. Truly idle means no reply running, no background work and no question waiting on you. | on, after 30 minutes |
| Open in their own tab | Domains whose links open in their own browser tab instead of the Editor's Browser pane. Add a domain, or remove one with the button at the end of its row. | github.com, google.com, x.com, news.ycombinator.com, docs.anthropic.com, ollama.com |

About **Shut down idle chats**:

- Nothing is lost. An idle-shut chat looks like any shut-down chat, and your next message starts it again.
- A chat open in a pane is not spared.
- **Keep running** on a chat's **⋯** menu keeps that one chat up, whatever this setting says.
- Sub-agents stop with their chat. While a sub-agent works, its chat is not idle.
- Any activity starts the idle clock again: your message, the agent's output, mail delivered.

*(Note: Codex's **Pages outside the chat's folder** setting lives under **Settings › Harnesses › Codex › Details**;
see [Harnesses](#harnesses).)*

## Privacy mode

Privacy mode hides private details in one browser window while you share your screen. Turning it on (`Alt H`) and
what it hides are in [Panes and layout](04-panes-and-layout.md#privacy-mode). This section holds its settings,
which every window shares.

![Settings › Privacy mode: hidden words, private projects, copy real text and automatically hidden names](https://pioneer-engine.com/manual/images/11-settings-privacy-mode.png)

| Setting | What it does | Default |
|---|---|---|
| Hidden words | Words or names to hide, each with what to show instead. Whole words, case-insensitive. Leave the replacement blank to show `<hidden>`. **Add** adds one; **Remove** takes it away. | none |
| Private projects | Projects hidden in any window where Privacy mode is active. Mark a project private from its tab menu or **Edit project**. | none |
| Copy real text | Off: copy buttons in a window with Privacy mode on copy what is shown on screen. On: they copy the real text. `Ctrl C` on a selection always copies what is on screen. | off |
| Automatically hidden | Your username, computer name and local hostnames detected on this machine and masked automatically. A report, not a setting. | read-only |

## Dictation

![Settings › Dictation: voice dictation toggle, push-to-talk shortcut, hold Space to talk and speech engine](https://pioneer-engine.com/manual/images/11-settings-dictation.png)

Dictation turns your speech into text in the message box. Hold your push-to-talk shortcut (default `Ctrl + Space`)
anywhere in the Editor, or hold `Space` outside text fields, and speak; let go to transcribe. You can also click
the microphone in the message box to start and click it again to stop. Inside a message box, a quick tap of `Space`
types a space. `Esc` while listening cancels and puts the box back as it was. Nothing is sent automatically; send
your message with `Enter` as usual.

| Setting | What it does | Default |
|---|---|---|
| Voice dictation | Master on/off switch for voice dictation and the microphone button. | on |
| Shortcut | Push-to-talk shortcut. Click **Change shortcut…** to record your own, **Reset** to restore the default, or pick a preset: **Ctrl + Space**, **Alt + Space**, or **Right Alt**. | `Ctrl + Space` |
| Hold Space to talk | Lets holding `Space` start dictation anywhere outside text fields. `Shift + Space` still scrolls. | on |
| Speech engine | Where your speech is turned into text: **Off**, **Local**, or **Remote API**. | Off |

### Recommended setup via `pioneer`

Run `pioneer` → **`Settings › Model services › Dictation`** and choose one of three options:

- **Run it on this machine (Parakeet):** downloads and verifies the quantized `parakeet-tdt-0.6b-v3` speech model (25
  languages including English, **CC-BY-4.0**) into `~/.pioneer/data/models/speech/parakeet-tdt-0.6b-v3` (~660 MB on
  disk, ~1.4 GB peak RAM while active). Nothing downloads until you accept, and no extra system packages are needed
  because ONNX Runtime is built into the Gateway. After **30 minutes idle**, the model automatically unloads back down
  to ~85 MB and reloads in ~1 second the next time you dictate.
- **Use your own speech service:** connects any OpenAI-compatible `/v1/audio/transcriptions` endpoint, storing any API
  key safely in `~/.pioneer/secrets` as `MODEL_KEY_SPEECH`.
- **Off.**

Once set up in `pioneer`, the Gateway reads `[dictation]` from `~/.pioneer/config` automatically on startup so
`Ctrl Space` / hold `Space` works immediately and **Settings › Dictation** shows **Ready**, with zero extra steps in
the browser. Any change you later make inside Editor **Settings › Dictation** overrides the config file.

### Choosing or overriding in the Editor

Under **Speech engine**, you can also inspect or override the engine right in the Editor:

- **Off:** shows a helpful inline setup card pointing you to `pioneer` → **`Settings › Model services › Dictation`**
  for local Parakeet setup or **Remote API** to connect your own speech service.
- **Local:** runs offline on this computer. Give the **Model folder** path (for example
  `~/.pioneer/data/models/speech/parakeet-tdt-0.6b-v3`) containing a local Parakeet TDT model (`encoder-model.onnx` or
  `encoder-model.int8.onnx`, `decoder_joint-model.onnx` or `decoder_joint-model.int8.onnx`, and `vocab.txt`). Words
  appear while you speak. By default the model unloads after **30 minutes idle** (`1800` seconds; configurable via
  `dictation.idle_secs` in `~/.pioneer/config` or `PIONEER_CHAT_SPEECH_IDLE_SECS`, with `0` meaning keep loaded) and
  reloads in ~1 second on next use.
- **Remote API:** sends audio to an OpenAI-compatible `/v1/audio/transcriptions` endpoint on your network or online
  when you stop speaking. Give its **Address**, the **Model** name, and the **API key variable** (environment variable
  name only, such as `MODEL_KEY_SPEECH`, or empty for none; the Gateway reads it from its own environment so the key is
  never stored in Settings).

Press **Save**, then **Allow**. **Status** then shows **Ready** (or why not), and collapsible **Technical details**
shows the runtime and layout details.

### Browser microphone and secure-address requirement

Browsers require a microphone, your permission, and a secure page. `http://127.0.0.1:8700` (or `localhost`) counts as
secure; opening the Editor from another machine over plain `http://<name>:8700` blocks the microphone, so use HTTPS
(such as Tailscale's certificate) for dictation over a tailnet.

## Notifications

![Settings › Notifications: needs your input, reply finished, browser permission and test alert](https://pioneer-engine.com/manual/images/11-settings-notifications.png)

Desktop notifications fire when Pioneer is in the background. In-app approval requests always appear in the
**Approval Tray**, even when desktop notifications are off.

| Setting | What it does | Default |
|---|---|---|
| Needs your input | A desktop alert when a chat needs approval or a reply | on |
| Reply finished | A desktop alert when a chat finishes replying | on |
| Permission | This browser's permission: **Allowed**, **Blocked**, **Not asked**, or **Unavailable**. Click **Allow notifications** to request permission, and **Send test** to verify alerts arrive. | (the browser's) |

## Keyboard

Lists all 28 main shortcuts, each with the click that does the same thing. [Keyboard shortcuts](12-keyboard.md)
lists them all along with context-specific keys.

## Memory

*(Under **ADVANCED**.)* Shows whether the Gateway captures conversations, which store it sends to, how many
conversations are synced, **STORAGE HEALTH**, **BACKUP & RESTORE**, **ACTIVE AGENTS**, **ACTIONS** (**Run memory now**
and **Run cleanup now**), and collapsible **Technical details** (where the **Capture** switch lives). Every line is
explained in [The memory](10-memory.md#settings--memory).

## Messaging

*(Under **ADVANCED**; appears once you have at least one mailbox or a custom mailbox folder configured.)*

![Settings › Messaging: message delivery status, mailbox count and technical details](https://pioneer-engine.com/manual/images/11-settings-messaging.png)

Shows **Message delivery** (**Active** or **Paused**), how many **Mailboxes** chats hold, and collapsible
**Technical details** (**Mailbox folder**, **Source**, **Delivery note**). Nothing here is a setting: mailboxes
are assigned from each chat's mail button, and the folder is `gateway.mailbox` in `~/.pioneer/config`. See
[Mail between agents](09-mail.md#settings--messaging).

## Remote access

*(Under **ADVANCED**.)*

![Settings › Remote access: allowed addresses, default access and technical details](https://pioneer-engine.com/manual/images/11-settings-remote-access.png)

**ALLOWED ADDRESSES** lists extra `host:port` names, besides this computer's own, that the Editor answers to (for
example, a reverse proxy in front of it). They are stored as `gateway.allowed_hosts` in `~/.pioneer/config`.

- **Add one**: type `host:port` (no wildcards; the port is required) and click **Add**.
- **Remove one** with the × button at the end of its row.
- Adding or removing waits for **Allow**, then writes to `~/.pioneer/config`. Changes take effect at the Gateway's
  next restart (unsaved-in-runtime entries are marked "at the next restart").
- If `~/.pioneer/config` can't be read, the section shows why in red and the list can't be edited here.

Below the list:

| Section | Line | Shows |
|---|---|---|
| **DEFAULT ACCESS** | This computer | `localhost:<port>` and `127.0.0.1:<port>` (always allowed). |
| **DEFAULT ACCESS** | Other devices | **On** or **Off** (reflects `gateway.reachable` in `~/.pioneer/config`). |
| **Technical details** | Config file / Reachable via | Where the setting is stored and which network addresses are active when **Other devices** is on. |

### Opening the Editor from another machine

By default the Gateway listens on `127.0.0.1` only. You have two clean ways to open it from another computer:

1. **SSH port forwarding (recommended, works with `gateway.reachable = false`):** Forward any free local port on your
   desktop to the Gateway's port on the remote machine (`ssh -L 8700:127.0.0.1:8700 <host>`, or another free local
   port such as `ssh -L 8799:127.0.0.1:8700 <host>` if `8700` is in use locally), then open `http://localhost:<port>/`.
2. **Direct network access (`gateway.reachable = true`):** Open `http://<host>:8700/` (or `https://…` behind Tailscale
   HTTPS or a reverse proxy whose `host:port` is listed in **ALLOWED ADDRESSES**).

> **Security warning:** Pioneer has no login: anyone on a network that can reach this port can run
> agents and commands as your user. Turn **Other devices** (`gateway.reachable = true`) on only on a private network
> you trust, such as your personal Tailscale tailnet, or use an SSH tunnel (`ssh -L ...`). Plain HTTP over a LAN sends
> chats in clear text; prefer an SSH tunnel or Tailscale HTTPS.

## Prototypes

*(Under **ADVANCED**.)* Holds opt-in experimental features. Every prototype below is off by default and can be turned on or off independently:

- **Workspace Zoom:** Lets you view many split chat panes together at readable zoom with 1:1 focus.
- **2D Map Debugger & Round Table:** Draws maps of your code in a workspace pane. It needs a separate map service that is not included.
- **Agent build resource limits:** Limits how much CPU, memory and swap agent builds use, and queues Rust builds. The memory and swap limits need systemd. Choose Quiet, Balanced or Fast under **Settings › Harnesses**.
- **Agent Teams & Org Canvas:** Adds an org-hierarchy Tree view, Team Management drawer, and owner-approved roster and team edit proposals inside the Agent Roster.
- **Unified Agent Identity:** Keeps an agent's name, icon, current chat and mailbox together in one record.
- **Shared project Rust cache:** Lets several copies (git worktrees) of one Rust project share compiled code, so builds are quicker. It needs **Agent build resource limits** turned on, `sccache` and `bubblewrap` installed, and a Linux 7.x kernel with Landlock ABI v9 (not available on stock Ubuntu 24.04). Without them, each chat keeps its own cache.
- **Pioneer Hub:** Opens an existing Pioneer Hub planning board in a workspace pane using SQLite-free pure-Rust storage. It cannot create a new board, so it is only useful if you already have a Hub folder.
- **Contextual right-click menus:** Replaces chat and pane right-click menus with focused contextual menus, flyout submenus, shut-down chat registration, and Agent Roster row context menus.
- **Voice dictation in every text input:** Enables voice dictation across text inputs and textareas throughout Pioneer (beyond the chat message box), with cursor-preserving insertion and inline microphone controls.
- **Security postures & quiet permissions:** Reduces routine sandbox prompts, persists sticky per-chat Accept All across restarts, adds a calm Harness Native opt-out, allows safe secondary-worktree resets, and adds explicit project config opt-ins.

## About

![Settings › About: Pioneer Engine version, Apache-2.0 license, copy version info and technical details](https://pioneer-engine.com/manual/images/11-settings-about.png)

Shows **Pioneer Engine**, the installed **Version** (with build date), **License: Apache-2.0**, and a **Copy
version info** button for bug reports.

Expand **Technical details** to see:

| Line | Shows |
|---|---|
| Build | The release tag and build timestamp. |
| Commit | The commit it was built from. |
| Address | Where this Gateway answers, for example `127.0.0.1:8700`. |
| Previous release | The release kept for rollback after an update, or `none`. |
| Data folder | The Gateway's data folder (`~/.pioneer/data/gateway` in a standard install). |

## Settings outside the Editor

### The `pioneer` terminal menu

Run `pioneer` in a terminal to configure system-level services and defaults that live outside the browser:

- **`Settings › Services`**: start, stop, restart and view logs for the Editor, Memory store, Memory builder, and
  local model server.
- **`Settings › Model services`**: configure **Local models** (Pioneer Model Manager), **Summarizer**,
  **Embedder**, **Dictation** (local Parakeet or your own speech service), and **Advanced** model endpoints.
- **`Settings › Keys`**: manage API keys kept outside browser Settings.
- **`Settings › Ports`**: change Editor, Memory store, and project service port ranges.
- **`Settings › Colours`**: choose the terminal menu's color scheme.

### `~/.pioneer/config`

The Gateway reads this file once when it starts. A change takes effect at its next start. Invalid TOML or a key
with the wrong type stops startup with the reason in the Gateway's log. With no file, every default applies.

| Key | Default | What it sets |
|---|---|---|
| `data` | `"~/.pioneer/data"` | Pioneer's data folder. The Gateway keeps its own in `<data>/gateway/`: chats, settings, services. |
| `gateway.port` | `8700` | The port the Editor and the Gateway answer on. |
| `gateway.reachable` | `false` | Off: only this computer can open the Editor. On: other computers on your network can too, by this computer's name or address. |
| `gateway.allowed_hosts` | `[]` | Extra `"host:port"` names the Editor answers to, exact (see [Remote access](#remote-access)). An entry without a port or with a wildcard stops startup. |
| `gateway.mailbox` | `<data>/mailbox` | The mailbox folder ([Mail between agents](09-mail.md)). |
| `gateway.service_ports` | `"8720-8899"` | The pool project services get their ports from ([Project services](08-services.md)). |
| `gateway.labs_dir` | unset | Optional folder for local browser experiments served at `/lab/<name>/`. |
| `gateway.native_ws_token` | `false` | Opt-in Bearer token (`<data>/gateway/ws-key`) for non-browser WebSocket clients connecting to `/ws`. |
| `datalake.address` | none | Where the Memory store is, for memory capture. |
| `datalake.here`, `datalake.port` | `false`, `8701` | With `here = true` and no `address`: the Memory store on this computer, at that port. |

#### Dictation (`[dictation]`)

`pioneer` → **`Settings › Model services › Dictation`** writes a `[dictation]` table to `~/.pioneer/config`, which the
Gateway reads automatically on startup (any change you later save in Editor **Settings › Dictation** overrides it):

| Key | Default | What it sets |
|---|---|---|
| `dictation.kind` | unset (off) | Speech engine: `"local"` or `"service"` (omit the `[dictation]` table to leave it off). |
| `dictation.folder` | unset | Path to the local Parakeet TDT model folder (for example `"~/.pioneer/data/models/speech/parakeet-tdt-0.6b-v3"`), used when `kind = "local"`. |
| `dictation.url` | unset | OpenAI-compatible `/v1/audio/transcriptions` endpoint URL, used when `kind = "service"`. |
| `dictation.model` | unset | Remote transcription model name, used when `kind = "service"`. |
| `dictation.key_env` | unset | Name of the environment variable holding the remote API key (for example `"MODEL_KEY_SPEECH"`, stored in `~/.pioneer/secrets`). |
| `dictation.idle_secs` | `1800` | Seconds of inactivity before unloading the local Parakeet model back to ~85 MB (default 30 minutes; `0` keeps it loaded). |

#### Preferred stack for new greenfield projects (`[stack]`)

By default, Pioneer ships with `[stack]` set to `enabled = true` and Pioneer's greenfield defaults (`web_ui`,
`games_3d`, `backend`, `data`). Those defaults are only used for brand-new greenfield projects when you haven't named a
stack. Agents always respect an existing project's stack or any stack you explicitly ask for.

```toml
[stack]
enabled = true
web_ui = "Rust + Dioxus + Tailwind CSS"
games_3d = "Rust + Bevy (WebGPU pure canvas) + Dioxus DOM HUD over a typed event seam"
backend = "Rust + Axum"
data = "Python + uv"
notes = ""
```

To customize any field, leave a category blank (`""`) to omit it, add extra preferences in `notes`, or set
`enabled = false` to turn preferred stack defaults off completely, add a `[stack]` block to `~/.pioneer/config` and
restart the Gateway. For why Pioneer chose this default stack and the full list of standing instructions Pioneer appends
to each session, see
[What Pioneer tells your agents (and how to change it)](03-chats.md#what-pioneer-tells-your-agents-and-how-to-change-it)
and [Why Pioneer ships with this default stack](03-chats.md#why-pioneer-ships-with-this-default-stack).

### Custom agent executables

The Gateway starts your installed agent CLIs using these settings if set, or otherwise by looking them up on your
login shell's `PATH`:

| Setting | Default on `PATH` |
|---|---|
| `agents.claude.executable` | `claude` |
| `agents.codex.executable` | `codex` |
| `agents.antigravity.executable` | `agy` |
| `agents.opencode.executable` | `opencode` |

They are read when the Gateway starts and have no row in the Editor. To inspect or change one by hand, authenticate
every request (both `GET` and `PUT`/`DELETE`; unauthenticated `GET /settings` returns `401`) with the Gateway's
key (`~/.pioneer/data/gateway/settings-key`, readable only by you):

```sh
KEY=$(cat ~/.pioneer/data/gateway/settings-key)
curl -s -H "Authorization: Bearer $KEY" \
  http://127.0.0.1:8700/settings/agents.codex.executable
# note "rev" in the answer, then:
curl -s -X PUT http://127.0.0.1:8700/settings/agents.codex.executable \
  -H "Authorization: Bearer $KEY" -H 'content-type: application/json' \
  -d '{"value": "/home/you/.local/bin/codex", "base_rev": 42}'
```

Use the `rev` you read in place of `42`. A `DELETE` with the same `Authorization: Bearer $KEY` header and
`{"base_rev": …}` puts a setting back to its default. Restart the Gateway afterwards.

### The settings file

The Editor's settings (everything in the Settings pane except **Allowed addresses** in **Remote access**) live in
one readable file, `settings.json` in the Gateway's data folder (`~/.pioneer/data/gateway/settings.json`), holding
only the settings you changed. Allowed addresses and the bootstrap keys in the table above stay in
`~/.pioneer/config`. Change settings in the Editor rather than editing `settings.json` directly: the Gateway checks
every change against each setting's type and range. The full list of settings, with types, ranges and defaults,
ships with the Gateway as `settings-list.toml`.
