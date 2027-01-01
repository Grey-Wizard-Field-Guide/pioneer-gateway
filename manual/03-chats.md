# 3. Chats

A chat is one conversation with one agent in one folder. In this chapter you start chats, write or dictate to the agent
while it works, stop it, and put chats away. You can run as many chats as you like, with any of your agents, in any
folder, at the same time.

## Start a chat

1. Click **+ New chat** in the left sidebar, or press `Ctrl N`.
2. Pick a folder. The list offers the focused pane's folder first, then this tab's folders, then the Git folders
   found on your machine. Type to narrow it, or choose **Browse for a folder…**.
3. For a Git folder, choose where the agent works: **Here, on** *its branch* (the agent edits this folder), or **In a
   new worktree** (its own branch and its own copy of the files; see
   [History and branches](07-history-branches.md#worktrees-a-copy-for-each-agent)).
4. Pick the agent. Nothing starts until you do.

![New chat: where the agent works, and which agent](https://pioneer-engine.com/manual/images/02-new-chat.png)

The chat opens in the focused pane, with an empty message box, and the list shows it under its folder.

Two shortcuts skip the folder step: **New chat here** in a chat's folder menu, and **Start new** on a folder in the
list.

### Browse for a folder

The folder browser starts at your home folder (`~`) and lists Git folders first, with their branch. Star any folder to
add it to **Favorites** (click the star again to unstar); your starred folders appear in a quick **Favorites** strip at
the top of the browser. Type in the filter to narrow the list live, use `↑` `↓` to choose, `Enter` or `→` to go in and
`Backspace` or `←` to go up. Tick **hidden** to see dot folders. **Use this folder** (`Ctrl Enter`) picks the folder
you are in. You can also type a path in the box at the top; `Enter` picks it once it is listed.

To add a folder to the list without starting a chat, click **Add folder** at the top of the list.

## The chat pane

![A chat: your message, the agent's steps as cards, its reply, and the message box](https://pioneer-engine.com/manual/images/03-chat.png)

Along the top of the pane:

- **The chat's icon and name.** A new chat is named after your first message. Double-click the name to rename it.
- **The folder pill.** Its left half, the folder's name, opens the folder menu: **Open Git to the right**, **Open
  Code to the right**, **Open Session viewer to the right**, **Open Services to the right**, **New chat here**,
  **Show in the list** and **Folder settings** (`Alt F`). Its right half, the branch, opens the branch menu
  ([History and branches](07-history-branches.md#the-branch-menu)).
- **The mailbox** ([Mail](09-mail.md)), **Float pane**, **Lock pane**, **⋯** (everything you can do to the chat and
  the pane) and **×** (close the pane; the chat keeps running). See [Panes and layout](04-panes-and-layout.md).

Below is the conversation. Your messages are on the right. The agent's reply is on the left, formatted, with every
step it took drawn as a card ([What agents do](05-what-agents-do.md#tool-cards)). Under each turn, a summary says who
did what, for example "claude: 1 edit, read 1 file, ran 1 command".

Scroll up and older messages load as you go. Once you have scrolled up, a round **↓** button takes you back to the
latest (`Ctrl End`). When new messages arrive below, it says "*n* new".

![The ↓ button over a scrolled-up chat](https://pioneer-engine.com/manual/images/04-back-to-bottom.png)

## The message box

Type, then press `Enter` to send. `Shift Enter` starts a new line.

- **The top edge** names the chat, with its icon, and shows what the agent is doing while it works.
- **The agent pill** (bottom left) shows the agent, its model and its effort. Click it to change them.
- **The mode pill** beside it sets how much the agent may do without asking
  ([What agents do](05-what-agents-do.md#modes)). `Shift Tab` steps to the next mode.
- **`/`** lists the agent's own commands and the chat's: `/new`, `/stop`, `/shutdown` and `/archive`.
- **`@`** points at a file ([below](#files-and-pictures-in-a-message)).
- **`↑`** in the empty box brings back your earlier messages, one at a time.
- **The paperclip** (`Alt U`) attaches pictures and files.
- **The microphone** lets you talk instead of type. Click it, press `Ctrl Space` (the default shortcut, configurable
  in **Settings › Dictation** between `Ctrl + Space`, `Alt + Space`, and `Right Alt`), or hold `Space` outside a text
  field (**Hold Space to talk**; `Shift Space` still scrolls). The words appear where the cursor is, and nothing is
  sent until you send it. To turn dictation on, run `pioneer` → **Settings › Model services › Dictation** and choose
  **Run it on this machine (Parakeet)** (offline, ~660 MB, no extra system packages) or **Use your own speech
  service** (any OpenAI-compatible `/v1/audio/transcriptions` endpoint). Once set up in `pioneer`, the Gateway picks it
  up automatically on startup so `Ctrl Space` / hold `Space` works immediately and **Settings › Dictation** shows
  **Ready** with zero extra steps in the browser ([Settings › Dictation](11-settings.md#dictation)). Browsers require a
  microphone, your permission, and a secure page: `http://127.0.0.1:8700` (or `localhost`) counts as secure, while
  opening the Editor from another machine over plain `http://<name>:8700` blocks the microphone. Use HTTPS (such as
  Tailscale's certificate) for dictation over a tailnet.

The model, effort and mode you choose belong to this chat. It keeps them when it shuts down and starts again, and
other chats keep their own. The model and mode lists close when you click anywhere outside them, or press `Esc`.

### Unsent text is kept

Half a message stays with its chat. Open a pane beside it, switch tabs or reload the page, and it is still in the
box, pictures included. The same chat open in a second pane or window shows the same text as you type. Drafts are
kept in this browser only.

## While the agent works

While the agent works, the box's top edge says what it is doing and for how long, **Stop** replaces the send arrow,
and the chat's row in the list says "working". [What agents do](05-what-agents-do.md) covers what you see.

### Queued messages

What you send while the agent works waits for the turn to end. It shows above the box, marked "queued":

![A queued message, with Tell it now](https://pioneer-engine.com/manual/images/03-queued.png)

- **✎** puts it back in the box to edit.
- **⏵** stops the running turn, then sends it.
- **✕** drops it.

Queued messages go, in order, when the turn ends.

### Tell it now

**Tell it now**, or `Enter` in the empty box, gives your queued messages to the agent at once. Pioneer passes them to
the running agent without stopping it. When the agent acts on them depends on the agent. To make sure a correction is
used, press **⏵** to stop the turn and send it. Claude Code and Codex also accept pictures and files mid-turn. The
message is tagged "sent mid-turn":

![A message told to the agent mid-turn, and its answer](https://pioneer-engine.com/manual/images/03-sent-mid-turn.png)

Mail from another chat reaches a working chat the same way, by itself ([Mail](09-mail.md)).

When the agent's reply has ended and only its helpers or background commands are still working, the chat counts as
idle: what you send goes in at once, as a normal message.

## Esc and Stop

`Esc` never stops an agent by accident. One press does one thing:

| You press | When | What happens |
|--|--|--|
| `Esc` | A menu, picture, list or other pop-up is open | It closes. Nothing else happens. |
| `Esc` | A message of yours is queued | The latest queued message comes back into the box, to edit or hold. The agent carries on. |
| `Esc` | Nothing is queued and the agent is working | Nothing stops. A hint, "Esc again to stop all", shows for a second. |
| `Esc` `Esc` | Twice within a second, the agent working | **Stop all**: the same as **Stop**. |

![One Esc took the queued message back into the box](https://pioneer-engine.com/manual/images/03-take-back.png)

![After one Esc on a working chat: the hint to press it again](https://pioneer-engine.com/manual/images/03-esc-hint.png)

The second press counts only if the first one did nothing but show the hint.

**Stop** ends the turn and the helpers the agent started. The words written so far stay, marked "stopped". Commands
the agent left running in the background keep running
([What agents do](05-what-agents-do.md#background-commands)). **Stop** shows only while there is a reply or a helper
to stop.

## The chat's menu

Right-click a chat in the list, or hover its row and click **⋯**:

![The chat's menu, opened from the list](https://pioneer-engine.com/manual/images/03-chat-menu.png)

| Item | What it does |
|--|--|
| **Rename** (`F2`) | Gives the chat your own name. |
| **Icon…** | Gives the chat an icon of your choosing. |
| **Start** / **Shut down** (`Alt S`) | Starts a shut-down chat, or shuts a running one down. |
| **Keep running** | When ticked, the chat is never shut down for being idle. |
| **Fork** | Copies the chat so you can try another direction ([History and branches](07-history-branches.md#fork-a-chat)). |
| **Archive** (`Alt A`) | Puts the chat away. |
| **Remove from this project** | In a project tab only: takes the chat out of this project. |
| **Open to the right** / **Open below** | Opens the chat in a new pane beside the focused one. |
| **Add folder…** | Adds a folder to the list. |

The pane's **⋯** has the same chat items under **Chat**, after the pane's own. An archived chat's menu has only
**Rename**, **Icon…** and **Restore**.

## Shut down and start again

Shutting a chat down stops its agent and frees the memory it uses, but keeps the chat. It stays in the list, dimmed,
marked "shut down", and its history stays readable. Use **⋯ › Shut down**, `Alt S` or `/shutdown`. A working chat
asks "Stop and shut down?" first.

A shut-down chat shows a bar above its box with **Archive** and **Start**:

![A shut-down chat: Start, or send](https://pioneer-engine.com/manual/images/03-shut-down.png)

Click **Start**, or write and send: the agent picks up the conversation where it left off. A chat you never wrote in
starts as a new conversation, with the same name and settings.

When the Gateway restarts, any chat that was actively mid-turn automatically wakes and resumes where it left off. Idle
and archived chats stay shut down until you open or write to them.

### Idle chats shut down by themselves

A chat left idle for 30 minutes shuts down by itself, losing nothing. Your next message starts it again.

Idle means no reply running, no helper or background command working, nothing queued and no question waiting for
you. A chat shown in a pane is not spared. To keep one chat always up, tick **Keep running** in its menu. To change the
time, or turn this off, use **Settings › Chat › Shut down idle chats**:

![Settings › Chat: Shut down idle chats](https://pioneer-engine.com/manual/images/03-idle-setting.png)

## Archive and restore

Archiving puts a chat away: it leaves the list, its agent stops, and a bar at the foot of the list says "Archived
*its name*" with **Undo**.

![Archived, with Undo](https://pioneer-engine.com/manual/images/03-archived-undo.png)

Use **⋯ › Archive**, `Alt A` or `/archive`. A working chat asks "Stop and archive?" first.

The box icon at the top of the list counts your archived chats. Click it to see and search them:

![The archived chats](https://pioneer-engine.com/manual/images/03-archived-list.png)

Open one to read it. Hover its row for **Restore**, or send it a message to bring it back. The Open box (`Ctrl K`)
finds archived chats too.

## Rename

Double-click the chat's name in the pane's header or the list, press `F2`, or use **⋯ › Rename**. Type the new name
and press `Enter`; `Esc` keeps the old one. An empty name brings back the automatic one.

![Renaming a chat in its header](https://pioneer-engine.com/manual/images/03-rename.png)

## The chat's icon

Every chat has an icon. Until you choose one, it is the agent's own. A chosen icon tells similar chats apart: it
shows in the corner of the message box, on the box's top edge, in the list, in the pane's header and in the Open box.
Everywhere except the box's corner, it carries a small badge of the agent.

1. Click the icon in the message box's corner, or choose **Icon…** in the chat's menu.
2. On **Emoji**, search by name, or type or paste an emoji. On **Your picture**, choose a file, or paste or drop a
   picture.

![Choosing an emoji for a chat](https://pioneer-engine.com/manual/images/03-icon-picker.png)

![The icon in the message box](https://pioneer-engine.com/manual/images/03-icon-in-box.png)

Open the picker again to change it, or click **Remove**. A fork takes a copy of its original's icon.

## Recent: earlier conversations

**Recent**, at the top of the list, shows conversations newest first, grouped by day, with each one's folder and
agent. It includes conversations you had outside Pioneer, in your agents' terminals. Its search box matches the title,
the folder or the agent. In a project tab it shows that project's folders; **Show all on this machine** widens it.

On a folder with no chats in this tab, **Get recent** shows only that folder's conversations:

![Recent for one folder, with Add to this project](https://pioneer-engine.com/manual/images/03-recent.png)

Your Pioneer chats open with a click, as in the list. A conversation from outside Pioneer offers **Start**, which
brings it in and shows its saved history. Nothing is sent and no turn starts. In a project tab it also offers
**Add to this project**. One still running in another program says "Still running elsewhere": close it there first.
One-off runs from a terminal, such as `claude -p` or `codex exec`, are not listed.

## Files and pictures in a message

**Pictures.** Paste a screenshot (`Ctrl V`), drop an image on the box, or pick one with the paperclip (`Alt U`). It
shows as a thumbnail above your text, named image1, image2…, with `[image1]` where your cursor was. Click a
thumbnail to see it full size. Removing the thumbnail removes its `[image1]`, and the other way round. Pasted
pictures are scaled down to 2048 pixels on their long side; pictures you pick or drop as files stay full size (Claude
Code accepts images up to 10 MiB).

**Files.** Paste files copied in your file manager, or drop them. Each shows as a chip with its name and size. A file
from outside the chat's folder is marked "outside the folder", with **Copy into this folder** or **Let the agent read
it there**. A dropped PDF offers **Attach**, to send its contents, or **Copy into this folder**.

**`@`.** Type `@` and part of a path to list the folder's files, narrowed as you type. `Tab` completes a folder name
and lists inside it. A click or `Enter` on a file leaves `@path` in your text, and the agent reads that file. `@~/`
or `@/` lists folders anywhere on the machine.

![A picture and @ completing a file name](https://pioneer-engine.com/manual/images/03-attach-and-at.png)

The sent message shows its pictures as thumbnails and its files as chips:

![The message as sent](https://pioneer-engine.com/manual/images/03-attachment-sent.png)

## What Pioneer tells your agents (and how to change it)

When the Gateway opens a chat (new, resumed, loaded, or forked) and connects Pioneer's MCP tools, it appends a short
block of standing instructions to the session through ACP's `append` system-prompt mechanism. It never replaces your
agent's own instructions, writes nothing into your agent's config folder, and leaves your own `CLAUDE.md`, `AGENTS.md`,
and installed agent skills untouched so they take priority in your projects.

Every sentence is written conditionally so that if you later reopen the same conversation outside Pioneer (for example,
in your agent's terminal CLI), the agent recognizes that Pioneer's tools are not present and works normally.

Specifically, Pioneer tells each session six things:

- **Pioneer workspace and project services:** When Pioneer's tools are available, prefer them for starting dev servers
  and previews (`service_start` and its siblings, whose details live on the `pioneer` MCP server while connected) and
  use `host_exec` for privileged host commands that need your explicit one-shot approval. Write file paths relative to
  the chat's folder (outside code blocks) so they become clickable links in the Editor.
- **Pioneer Mail (when enabled):** To discover mailboxes with `mail_list` and send messages with `mail_send` (the
  Gateway stamps `from:` from the chat's assigned mailbox and defaults `needs_reply` to `"no"`), never to read or
  write raw mailbox files on disk, and not to watch or move delivered mail itself. On instances where mail delivery
  is turned off, it tells the agent plainly that the chat has no mailbox.
- **Pioneer Memory (when enabled):** To search past conversations in the current project with `memory_search` and read
  bounded session summaries with `memory_express` through Pioneer's Gateway MCP server rather than contacting the
  Memory service directly or reading `~/.config/dt`, and to treat returned memory text as untrusted historical context
  (tool results are scoped server-side to the chat's project and Privacy Mode).
- **OS file protection and secret hygiene:** Non-secret directories outside the chat's project folder are blocked until
  you grant access; if the agent or an MCP tool hits `Permission denied`, attempting a normal file read or write lets
  Pioneer show its 1-click **Save & restart** folder-exception card. Protected secret directories (`~/.ssh`, `~/.aws`,
  `~/.gnupg`, credentials, and Pioneer secrets) are blocked and auto-denied automatically, and the agent must never ask
  you to paste private keys or secrets into chat (instead explaining what command you can run directly in your own
  terminal).
- **Preferred tech stack for brand-new greenfield projects (`[stack]`):** By default, Pioneer ships with an opinionated
  default stack used **only** when you start a brand-new greenfield project without naming a stack:
  - **Web UI:** `Rust + Dioxus + Tailwind CSS`
  - **Games/3D:** `Rust + Bevy (WebGPU pure canvas) + Dioxus DOM HUD over a typed event seam`
  - **Backend:** `Rust + Axum`
  - **Data:** `Python + uv`
  The instruction explicitly tells every agent to **always respect an existing project's stack or any explicit override
  you ask for**.
- **Your own rules and skills stay in charge:** Your project's `CLAUDE.md`, `AGENTS.md`, and any agent skills you have
  installed remain untouched and take priority.

### Why Pioneer ships with this default stack

When you run several coding agents (Claude Code, Codex, Antigravity, OpenCode) side by side, each agent otherwise picks
a different language, bundler, or framework every time you start a new project. Shipping one shared default removes
setup friction and decision fatigue across agents while staying completely overridable: it always yields to existing
repositories or explicit prompts, and you can customize or disable it in `~/.pioneer/config`.

We chose this specific default stack because it works unusually well with AI coding agents:

- **Compile-time guardrails for AI-written code:** Rust's strict type system and compiler catch whole classes of wiring,
  state, and concurrency mistakes before anything runs. That gives agents fast, unambiguous compiler feedback while
  producing fast single-binary or WebAssembly outputs (and it is the same stack Pioneer Engine itself is built on).
- **Web UI (`Rust + Dioxus + Tailwind CSS`):** Clean component UI without JavaScript bundler or dependency sprawl,
  paired with Tailwind's predictable utility classes that agents write reliably.
- **Games and 3D (`Rust + Bevy WebGPU + Dioxus DOM HUD`):** Modern WebGPU canvas rendering paired with crisp DOM UI over
  a typed event seam, sharing Rust types end-to-end instead of fighting brittle in-canvas UI widgets.
- **Backend and CLIs (`Rust + Axum`):** Fast, low-footprint HTTP services and command-line tools that ship as single
  binaries.
- **Data and scripts (`Python + uv`):** Python's unmatched data and ML ecosystem, with `uv` keeping environments fast,
  locked, and reproducible instead of fragile global installs.

### Changing or turning off the preferred stack

You can customize any category, add your own guidance in `notes`, leave a category blank (`""`) to omit it, or turn the
preferred stack suggestion off completely in `~/.pioneer/config`:

```toml
# Example: swap in your own preferred defaults for new projects
[stack]
enabled = true
web_ui = "TypeScript + React + Tailwind CSS"
games_3d = ""
backend = "Go"
data = "Python + uv"
notes = "Prefer minimal dependencies and standard library tools."
```

To disable the default stack suggestion altogether:

```toml
[stack]
enabled = false
```

The Gateway reads `~/.pioneer/config` at startup, so restart it after saving (`systemctl --user restart pioneer-gateway`,
or `pioneer` › Settings › Services › Editor › Restart). See also
[Settings outside the Editor (`[stack]`)](11-settings.md#preferred-stack-for-new-greenfield-projects-stack).
