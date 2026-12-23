# 1. What Pioneer is

With Pioneer you run several AI coding agents at once, each in its own folder, and watch everything they do. You
write to an agent in a chat. The agent reads your code, runs commands and makes changes. You follow each step,
answer its questions and check what it changed, all in one browser window.

Pioneer Engine is open source under the Apache-2.0 license. Optional local models use permissive open licenses and
never download until you accept.

## The parts

| Part | What it does | Where it runs |
|--|--|--|
| **The Editor** | The page you work in: your chats, panes, files and settings. | Any browser tab. Every tab and window shows the same chats. |
| **The Gateway** | Starts your agents, keeps every conversation and your layout, delivers mail between agents and runs your projects' servers. | Any Linux machine you control (your workstation, a home server, or a remote box), running as a background service. That is why the Editor lives in your browser: you can open it from another machine or over your tailnet while your agents keep working. |
| **The memory** (optional) | Local conversation store and Session viewer so you can keep conversations, read them back, and (with an embedder) search them. | This machine or another of yours. Pioneer works without it. |
| **Pioneer Model Manager** (optional) | Runs free open-source summary and search models on your own machine, downloading nothing until you agree. | Comes with the Memory store and runs locally on port `8706` (`pioneer-models`). |

Closing the browser stops nothing. The Gateway keeps your agents running, and the next time you open the Editor
everything is where you left it. If the Gateway restarts while an agent is mid-turn, that chat automatically wakes and
resumes where it left off. Idle and archived chats stay shut down until you open or write to them, with their whole
history kept.

## The agents you bring

Pioneer has no coding agent of its own. It runs the AI coding agents you already install, with your own accounts:

- **Claude Code** (`claude`), Anthropic's agent, signed in with your Claude login. Supports fork, rewind, steering with
  attachments, worktrees, and images up to 10 MiB.
- **Codex** (`codex`), OpenAI's agent, signed in with your ChatGPT login. Supports fork, rewind, steering with
  attachments, worktrees, and inline HTML visualizations.
- **Antigravity** (`agy`), signed in with `agy acp --login`. Supports steering, live sub-agents, and worktrees.
- **OpenCode** (`opencode`), signed in with `opencode auth login`. Supports steering and worktrees.

You can also add custom Agent Client Protocol (ACP) agents by placing drop-in `.toml` files in `~/.pioneer/agents/`.

You install each agent yourself, from its maker; Pioneer never installs or updates them
([Install and first run](02-install-and-first-run.md)). The Gateway finds them on your `PATH`. Their conversations
stay in their own files, as when you use them in a terminal, so a chat you start in Pioneer can also be opened in the
agent's own CLI, and the other way round.

The Gateway talks to each agent through the Agent Client Protocol (ACP). Claude Code and Codex support native fork,
rewind, and mid-turn attachments; Antigravity and OpenCode do not yet.

Each agent keeps its own character. Its modes, models and commands appear in Pioneer under the agent's own names. To see
everything Pioneer appends to a new chat session (and how to change or turn off its default greenfield tech stack), see
[What Pioneer tells your agents](03-chats.md#what-pioneer-tells-your-agents-and-how-to-change-it).

## A first look

![The Editor: a chat, with the Code pane beside it](https://pioneer-engine.com/manual/images/01-screen.png)

The Editor has a two-strip top bar over the list and your panes:

1. **Top bar (row 1).** From left to right: the Pioneer Engine mark, the sidebar toggle (`Ctrl B`), **Pioneer
   Engine**, the search box (**Search chats, folders…**, `Ctrl K`), the clickable **System Health dot** (which expands
   into a live pill such as `1 waiting · 1 chat working` when chats are active), the **Privacy mode** eye
   ([Privacy mode](04-panes-and-layout.md#privacy-mode)), **?** for keyboard shortcuts, the notched **Settings** cog
   (`Ctrl ,`), and **+ New chat** (`Ctrl N`).
2. **Tab strip (row 2).** A full-width bar starting with **Everything** (every folder and chat), followed by a tab for
   each project you create, with status dots, an uncommitted Git warning bar with **Δ**, and a right-click tab menu
   ([Panes and layout](04-panes-and-layout.md#tabs-and-projects)).
3. **The list.** Your folders and the chats in them, with an **Agents ▾** filter and what each chat is doing. `Ctrl B`,
   or the sidebar toggle beside the Pioneer mark, hides it.
4. **A chat pane.** The header names the chat, with its folder and branch, and holds the pane's buttons. Below is the
   conversation, with each step the agent took drawn as a card.
5. **The message box**, where you write or dictate. Its top edge names the chat and says what the agent is doing.
6. **Another pane**, here **Code**. A pane can show a chat, Code, Git, a web page, Settings, the Session viewer or
   Services.
7. **Your agents**, at the foot of the list, showing whether each one is signed in.

The **System Health dot** is green while the Editor is connected to the Gateway. Click it to open its status popover
with the Gateway link, Memory status, active sessions, and a shortcut to **Memory settings…**. If the Gateway restarts,
the dot turns red and the page connects again by itself.

Under each chat pane is its status line: the agent and its state, how full the conversation is, the tokens and the
cost so far, and the folder's check-in status ([What agents do](05-what-agents-do.md#usage-and-check-in)).

## What to read next

- [Install and first run](02-install-and-first-run.md) to get Pioneer running.
- [Chats](03-chats.md) to start working with an agent.
