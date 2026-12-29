# 5. What agents do

While an agent works, the Editor shows the steps the agent reports: what it is doing now, the files it reads, the
commands it runs, the changes it makes and the helpers it sends off. A command can do more than its card shows.
Whether the agent asks before acting depends on its mode. This chapter shows you how to follow the work, answer the
agent's questions and set the mode.

## The working line

While the agent works, the right end of the message box's top edge says what it is doing and for how long. The left
end always names the chat.

![The working line: reading a file, 1 second in](https://pioneer-engine.com/manual/images/05-working-line.png)

| It says | What is happening |
|--|--|
| Reading *file*, Running *command*, Writing, Searching *pattern*, Fetching *address* | The step the agent is taking now. Between steps it shows the last one, such as "Read api.py". |
| Thinking | The agent is reasoning before it acts. |
| *A helper's name* · *what it is doing*, or *n* sub-agents working | Its helpers are working ([below](#sub-agents)). |
| Waiting on you · approve the edit (amber) | The agent has asked you something. Click the line to go to the question. |
| Stopping… | You pressed **Stop**; the agent is finishing up. |
| 2 agents working | The reply is over, but helpers it started are still working. |
| Still running: *command* | The reply is over, but a command it started is still running ([below](#background-commands)). |

The same turning ring shows on the chat's row in the list. When chats are active or waiting, the System Health dot in
the top bar expands into a pill counting across all chats (for example, `1 waiting · 1 chat working`), with a hover
popover that lists each chat and lets you act on or jump straight to it; the dot itself still turns amber or red for
Gateway or Memory issues (click it for details).

A desktop notification comes when a chat you aren't looking at finishes, or waits on you. The browser asks for
permission the first time. **Settings › Notifications** turns each kind on and off ([Settings](11-settings.md)).

## Tool cards

Each step the agent takes is a card in the conversation, in the order it happened:

![Tool cards: a read, a search, an edit with its change, and a command](https://pioneer-engine.com/manual/images/05-tool-cards.png)

- The letter and word say what kind of step it is: **R** Read, **E** Edit, **S** Search, **$** Run, **F** Fetch,
  **D** Delete, **M** Move. Then what it worked on.
- On the right, how it went: ✓ done, *running*, *failed*, or *not run* (you said no, or it was stopped).
- An edit card shows its `+` and `−` line counts and, opened, the change line by line. A file named on a card opens
  with a click ([Files, links and media](06-files-links-media.md)).
- Click a card to open or close it. Opened, it shows what the agent gave the tool and what came back.
- Pictures a tool makes or reads show on its card ([Files, links and media](06-files-links-media.md#pictures)).

Under each turn, a row of chips sums up who did what, one chip per worker. Click one to show only that worker's
steps; click it again to show everyone's.

### Thinking

When the agent reasons before it answers, a **Thinking** fold sits above that part of the reply. Click it to read the
reasoning. You can control how tool cards and thinking folds expand in **Settings › Message display**
([Settings](11-settings.md#message-display)).

![The Thinking fold, opened](https://pioneer-engine.com/manual/images/05-thinking.png)

## Approvals

When the agent wants to do something you haven't allowed, it asks first. The card turns amber, says what it wants
("claude wants to edit"), and offers the agent's own answers:

![Claude asking before an edit](https://pioneer-engine.com/manual/images/05-approval.png)

Click an answer, or press its number and then `Enter`. `Tab` moves between the answers. The chat's row, its tab and
the top bar all show that a chat is waiting on you, so you can find it from anywhere. `Esc` `Esc`, or **Stop**, stops
the turn instead, and the step shows as not run.

### Approval Tray

When a chat in another pane, another tab, or scrolled out of view needs an answer, a floating **Global Approval Tray
(Approval Tray)** appears in the top-right corner of the Editor (and the same pending items appear in the top bar's
`N waiting` hover popover). From there you can:

- Click **Allow** or **Deny** without leaving the pane you are working in.
- Approve an inline folder exception ([below](#os-file-protection)).
- Click **Jump ↗** to go straight to that chat. If your focused pane is locked, **Jump ↗** respects the lock instead of
  overwriting what you pinned.

Some answers last: Claude's "don't ask again" answers, and Codex's "always allow" or "always reject" rules. The agent
then stops asking for the same thing. Claude keeps them in that folder's Claude settings; Codex keeps its rules for
every folder. **Settings › Permissions** lists every kept answer and lets you revoke it
([Settings](11-settings.md#permissions)).

## OS file protection

**OS file protection** is **optional and off by default in Pioneer 0.1.3**. Turn it on in **Settings › Permissions**
(where you can toggle it globally and per agent). Turning OS file protection on, or adding a folder exception, applies
to chats started or restarted after the change; restart open chats to cover them. When OS file protection is off,
shell commands inside your project default to your agent's normal approval prompts (or your saved Application Grants /
**Accept all**) rather than auto-running unguarded, while file reads and edits inside the project stay smooth.

When OS file protection is enabled, Pioneer runs each enabled agent inside a Linux kernel **Landlock** file boundary
that limits the agent to its own project folder (or linked `.git` metadata) plus any folder exceptions you explicitly
approve, and workspace commands inside that confined project can run automatically. Pioneer has no login: any program
running on this computer can open the Editor and approve requests. OS file protection guards against stray file access
outside your project, not a hostile agent attacking local ports.

- **Protected secret folders** (such as `~/.ssh`, `~/.aws`, `~/.gnupg`, `~/.config/{gh,gcloud,rclone,sops}`, and
  Pioneer's own secrets and data directories) are automatically blocked by the OS boundary and cannot be added as
  folder exceptions in **Settings › Permissions**.
- **Desktop keyring sign-in and session D-Bus:** When the `xdg-dbus-proxy` package is installed, Pioneer routes
  `DBUS_SESSION_BUS_ADDRESS` through a filtered, keyring-only D-Bus proxy so agents can reach saved login tokens.
  Blocking direct AF_UNIX connections to your raw desktop session bus at the kernel level requires Linux Landlock
  ABI v9+ (Linux 7.x) or Bubblewrap (`bwrap`); on older distro kernels (`< ABI 9`, such as Ubuntu 24.04 or Debian 13),
  Landlock enforces filesystem boundaries and hides `/run/user/$UID` from directory reads, but cannot block direct
  AF_UNIX `connect()` calls without `bwrap`. Without `xdg-dbus-proxy`, the filtered keyring proxy is not active.

### 1-click folder exceptions

When OS file protection is enabled and an agent tries to read or write a non-secret folder outside its project (for
example, a shared library or tool configuration directory) and hits `Permission denied`, Pioneer shows an approval card
in the chat and in the **Approval Tray**:

1. Choose the access level (**R**/**W**/**X** or **Read only** / **Read & write**) and scope.
2. Click **Save & restart**.

Pioneer saves the exception, restarts the chat with the new access, and automatically continues the task. You can view
or remove saved folder exceptions at any time in **Settings › Permissions** ([Settings](11-settings.md#permissions)).

### Host command approvals (`host_exec`)

When OS file protection is enabled and a task genuinely requires a direct host command outside OS file protection, an
agent can request a `host_exec` approval. Pioneer shows the exact command and its working directory in an approval card,
in the chat and in the **Approval Tray**, and never runs it until you explicitly allow it.

## Modes

A mode sets how much the agent may do without asking, from read-only to everything. The mode pill in the message box
shows the agent's own modes, by its own names:

![Codex's modes](https://pioneer-engine.com/manual/images/05-mode-menu.png)

- **Claude Code**: Manual, Accept edits, Plan, Auto, Bypass permissions. Claude Code decides which of these it offers.
- **Codex**: Read-only, Workspace access, Auto review, Full access, with Codex's collaboration modes under them.
- **Antigravity**, **OpenCode**, and custom ACP agents: show the modes each agent offers over ACP.

Click the mode pill to choose, or press `Shift Tab` in the box to step to the next mode. The chat keeps the mode you
choose ([Chats](03-chats.md#the-message-box)).

In Claude Code's **Plan** mode, Claude plans first and changes nothing. When its plan is ready, it asks you to
approve it.

### The mode a new chat starts in

Choose the mode each agent's new chats start in, for every folder in **Settings › Harnesses**, or for one folder in
**Settings › Folders** (the folder's choice wins). **Folder settings** (`Alt F`) in the folder menu takes you there.
See [Settings](11-settings.md#folders).

## Plans

When the agent makes a plan, it shows as a **Plan** card that ticks off each step as the agent goes:

![A plan, two of three steps done](https://pioneer-engine.com/manual/images/05-plan.png)

## Sub-agents

An agent (such as Claude Code, Codex, or Antigravity) can hand part of the work to helpers, called sub-agents, that
work at the same time. Each one shows in the conversation, branching off the turn like a Git graph, and as a row under
the chat in the list:

![Two helpers: one done, one still working](https://pioneer-engine.com/manual/images/05-sub-agents.png)

- A helper shows its name, the task it was given and, while it works, its own steps, in its own color.
- When it finishes, it closes to one line with its result, its count of tool calls and its time. In the list, it
  folds into "*n* done".
- **Open ↗** shows the helper on its own, read-only: its task, its steps and its result. `Alt ←` or `Esc` returns to
  the chat. `Ctrl`-click **Open ↗** to open it in a pane to the right.

![A helper opened on its own](https://pioneer-engine.com/manual/images/05-sub-agent-open.png)

**Stop** and `Esc` `Esc` stop the helpers along with the turn.

## Background agents

Claude can send helpers off in the background and end its reply while they work. The Editor follows them until they
finish:

- Their cards say "working", with a turning ring and a clock, and are tagged "background".
- The chat's row says "claude · 2 agents working", and so does the top bar and the box's top edge.
- When one finishes, it folds into the chat's "*n* done" by itself. If you weren't looking at the chat, its row says
  "1 finished" until you show it.
- A helper that picks up again keeps its card, which counts its runs ("3 runs").

While only helpers are working, the chat counts as idle: what you send goes in at once. **Stop**, or `Esc` `Esc`,
stops them.

## Background commands

Claude Code and Codex can leave a command running when their reply ends: a watcher, a long build, a test run. The
Editor shows it as running until the command itself ends:

![A command left running in the background](https://pioneer-engine.com/manual/images/05-background-command.png)

- Its card says "running in the background", with a turning ring, a clock and its latest output. A Claude command's
  card has **Output**, which opens what it has written so far in Code.
- A row under the chat names the command. The box's top edge says "Still running:" and the command, or the
  description the agent gave it. The list and the top bar count "1 command working".
- When it ends, the card says "finished" or "failed", with its exit code ("finished · exit 0") or, from Claude, its
  one-line summary.
- If the chat shuts down or the Gateway restarts while it runs, the card says "no longer followed".

You can keep talking to the agent while a command runs.

**Stop and `Esc` `Esc` don't stop background commands.** They are often meant to outlive the reply, and neither
agent lets another app stop a single command. Codex ends its commands when its chat shuts down; Claude's carry on. For
a server you want to keep running, stop and restart yourself, use **Services** ([Services](08-services.md)).

## Usage and check-in

The status line under each chat shows the agent and its state, how full the conversation is, the tokens in and out,
and the cost so far.

On its right is the folder's check-in status: how many files have changed since the last commit, with their lines
added and removed, and how long ago that commit was ("1 file · +3 −2 · 4 h"). It turns amber, then red, the longer
the work goes uncommitted. Each folder sets its own times in **Settings › Folders** ([Settings](11-settings.md#folders));
**Settings › Chat** sets the times new folders start with. **Request check-in** asks the agent to commit and push.
While a turn runs, the request waits for it to end.
