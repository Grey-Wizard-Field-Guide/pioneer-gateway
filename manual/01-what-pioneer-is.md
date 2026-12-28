# 1. What Pioneer is

With Pioneer you run **Persistent Agents** across your **Projects** and watch everything they do in one browser window.
You talk to coding agents in chats beside your code, Git history, and previews. When a job runs across days or fills a
context window, you roll that agent cleanly into a fresh session (or onto another AI coding harness) while keeping its
identity, mission, standing rules, mailbox, and memory lineage intact.

Pioneer Engine is open source under the Apache-2.0 license. Optional local models use permissive open licenses and
never download until you accept. Pioneer runs on Linux (x86_64).

## Persistent agents, not throwaway chats

Most coding tools treat every chat as a disposable thread that ends when context fills up. Pioneer gives you three
connected pieces so your work compounds instead of resetting:

- **Project-first workspaces:** Every top tab is a real Project with its own folders, chats, and running services
  (fresh installs open in one editable **Default** project you can rename or delete anytime).
- **Persistent Agents in the Agent Roster:** Turn any role into a Registered Agent with a lasting Name, Role, Core
  Mission, Standing Rules, optional Mailbox, and Session Pedigree. Build agents from scratch (**+ New Agent**), promote
  an active chat (**Convert to Agent**), roll into a fresh session or switch providers (**Roll**), or bring in an
  external CLI thread read-only (**Roll from Harness**). See [Getting started](getting-started.md).
- **Local Memory with built-in backup:** Keep every conversation on your own machine, compress long sessions into
  reusable Roll handoffs with optional local models, monitor **Storage health**, and schedule backups to another drive
  ([The memory](10-memory.md)).

## The parts

| Part | What it does | Where it runs |
|--|--|--|
| **The Editor** | The page you work in: project tabs, **Agent Roster**, chats, panes, files, and settings. | Any browser tab. Every tab and window shows the same chats. |
| **The Gateway** | Starts your agents, keeps every conversation, Registered Agent, and layout, delivers mail between agents, and runs your projects' servers. | Any Linux machine you control (your workstation, a home server, or a remote box), running as a background service. That is why the Editor lives in your browser: you can open it from another machine or over your tailnet while your agents keep working. |
| **The memory** (optional) | Local conversation store with Session viewer, Storage health, and built-in Backup & Restore so you can keep conversations, roll agents with context, and (with an embedder) search them. | This machine or another of yours. Pioneer works without it. |
| **Pioneer Model Manager** (optional) | Runs free open-source summary and search models on your own machine, downloading nothing until you agree. | Comes with the Memory store and runs locally on port `8706` (`pioneer-models`). |

Closing the browser stops nothing. The Gateway keeps your agents running, and the next time you open the Editor
everything is where you left it. If the Gateway restarts while an agent is mid-turn, that chat automatically wakes and
resumes where it left off. Idle and archived chats stay shut down until you open or write to them, with their whole
history kept.

## The harnesses you bring

Pioneer has no coding agent of its own. It runs the AI coding harnesses you already install, with your own accounts:

- **Claude Code** (`claude`), Anthropic's agent, signed in with your Claude login. Supports fork, rewind, steering with
  attachments, worktrees, and images up to 10 MiB.
- **Codex** (`codex`), OpenAI's agent, signed in with your ChatGPT login. Supports fork, rewind, steering with
  attachments, worktrees, and inline HTML visualizations.
- **Antigravity** (`agy`), signed in with `agy acp --login`. Supports steering, live sub-agents, and worktrees.
- **OpenCode** (`opencode`), signed in with `opencode auth login`. Supports steering and worktrees.

You can also add custom Agent Client Protocol (ACP) agents by placing drop-in `.toml` files in `~/.pioneer/agents/`.

You install each harness yourself, from its maker; Pioneer never installs or updates them
([Install and first run](02-install-and-first-run.md)). The Gateway finds them on your `PATH`. Their conversations
stay in their own files, as when you use them in a terminal, so a chat you start in Pioneer can also be opened in the
harness's own CLI, and the other way round.

The Gateway talks to each harness through the Agent Client Protocol (ACP). Claude Code and Codex support native fork,
rewind, and mid-turn attachments; Antigravity and OpenCode do not.

Harnesses keep their own character. Their modes, models and commands appear in Pioneer under their own names.
Configure installed harnesses in **Settings › Harnesses**, and manage your reusable Registered Agents in the **Agent
Roster** and **Settings › Agents**. To see everything Pioneer appends to a new chat session (and how to change or turn
off its default greenfield tech stack), see
[What Pioneer tells your agents](03-chats.md#what-pioneer-tells-your-agents-and-how-to-change-it).

## A first look

![The Editor: a chat, with the Code pane beside it](https://pioneer-engine.com/manual/images/01-screen.png)

The Editor has a two-strip top bar over the list and your panes:

1. **Top bar (row 1).** From left to right: the Pioneer Engine mark, the sidebar toggle (`Ctrl B`), **Pioneer
   Engine**, the search box (**Search chats, folders…**, `Ctrl K`), the clickable **System Health dot** (which expands
   into a live pill such as `1 waiting · 1 chat working` when chats are active), the **Privacy mode** eye
   ([Privacy mode](04-panes-and-layout.md#privacy-mode)), **?** for keyboard shortcuts, and the notched **Settings** cog
   (`Ctrl ,`).
2. **Tab strip (row 2).** A full-width bar holding your project tabs (starting with an editable **Default** project on
   a fresh install) plus **+**, with status dots, an uncommitted Git warning bar with **Δ**, and a right-click tab menu
   ([Panes and layout](04-panes-and-layout.md#tabs-and-projects)).
3. **The list.** Your folders and the chats in them, with **Folders**, **Recent**, archived chats, and a **Harnesses ▾**
   filter on Row 1, and **+ New chat** (`Ctrl N`) beside **Add folder** on Row 2. `Ctrl B`, or the sidebar toggle
   beside the Pioneer mark, hides it.
4. **A chat pane.** The header names the chat, with its folder and branch, and holds the pane's buttons. Below is the
   conversation, with each step the agent took drawn as a card.
5. **The message box**, where you write or dictate. Its top edge names the chat and says what the agent is doing.
6. **Another pane**, here **Code**. A pane can show a chat, **Agent Roster**, **Code**, **Git**, a web page,
   **Settings**, the **Session viewer**, or **Services**.
7. **Agent Roster and your harnesses**, at the foot of the list: click **Agent Roster** to open your Registered Agents
   directory, and see whether each installed harness is signed in.

The **System Health dot** combines Gateway connection and Memory health: **green** when connected and Memory is healthy
(or not configured), **amber** while reconnecting or when Memory is checking, paused, or reporting a warning (such as
low storage or failed jobs), and **red** when disconnected from the Gateway or when Memory is unreachable or reports an
error. Click the dot to read the exact reason in its popover, jump straight to **Open Memory settings… →**, or check
active sessions; if the Gateway restarts, the page connects again by itself. See
[The dot in the top bar isn't green](13-troubleshooting.md#the-dot-in-the-top-bar-isnt-green).

Under each chat pane is its status line: the harness and its state, how full the conversation is, the tokens and the
cost so far, and the folder's check-in status ([What agents do](05-what-agents-do.md#usage-and-check-in)).

## What to read next

- [Install and first run](02-install-and-first-run.md) to get Pioneer running.
- [Getting started](getting-started.md) to build your first Persistent Agent and learn the core workflow.
- [Chats](03-chats.md) for day-to-day chat controls, dictation, and queueing.
