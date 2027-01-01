# 10. The memory

The memory keeps your conversations with your agents. The Gateway sends each conversation to the **Memory store**,
which stores it, and the **Memory builder** builds compressed summaries of it at several levels of detail. In the
Editor you can look at any chat's memory in the **Session viewer**: how the memory has compressed it, and what a read
of it at a given size gives back.

## What is captured, and when

The Gateway captures conversations from all four built-in agents: Claude Code, Codex, Antigravity and OpenCode.
Through unified Gateway capture, each Editor chat is stored cleanly under its own session ID, and agents that also keep
their own conversation files on disk are read cleanly during background sweeps.

- **At the end of each turn** the Gateway sends that chat's conversation.
- **Every ten minutes** (the first time a minute after the Gateway starts) it sweeps conversations on this
  computer for anything the memory does not have yet, and sends it. For agents that keep their own session files
  on disk, that includes conversations you had outside the Editor, in a terminal or another editor.
- **A send that fails is kept and tried again** until it is in, across restarts of the Gateway.
- **Nothing is stored twice.** A part of a conversation the memory already has is not sent again.
- **A fork is captured as a conversation of its own**, with its copied history.
- **Renaming a chat** sends the new name to the memory. A chat never sent yet takes the name with its first
  send.

## Recalling past conversations from any chat

When Memory is enabled, every chat in Pioneer 0.1.4 (Linux x86_64) receives two built-in read-only tools on Pioneer's
per-session MCP server:

- **`memory_search`:** searches past conversations in this chat's project by meaning (`question`, optional `scope` and
  `k` up to 10) and returns bounded snippets framed as untrusted historical context.
- **`memory_express`:** renders a bounded summary (`budget` 200–4000, `focus` `"recent"` or `"uniform"`) of a specific
  session returned by `memory_search`.

All memory queries sent through these tools are mediated by the Gateway and scoped server-side to the calling chat's
project and Privacy Mode. Enabling Privacy Mode in any live window hides private-project memories from these two tools
in every chat. On Linux in Pioneer 0.1.4, agents are instructed to use Pioneer's Memory tools, while direct loopback
access to the local Memory store is not yet blocked at the OS sandbox layer.

### When the memory works

Each chat is saved the moment it happens. Summaries and search come later: the memory works through new chats once an
hour, so a new chat's summary can take up to an hour to appear. Once a night (3 a.m. your local time) it catches up on
anything left over, queueing up to three catch-up narrations by default (`store.nightly_poke_max`), since those calls
may be billed; separate nightly indexing work can also use your embedder for additional conversations. You can also run
a memory pass or cleanup immediately at any time from **Settings › Memory** using **Run memory now** or **Run cleanup
now**.
The automatic schedule is configured through the memory service's settings.

### When capture is on

Capture needs two things:

- **A Memory store to send to.** `~/.pioneer/config` names one with `datalake.address`, or with
  `datalake.here = true` (the Memory store on this computer). With neither, there is nowhere to send and
  capture is off.
- **The memory's own client, `dt`.** The Gateway sends through it. A standard install puts it in
  `~/.pioneer/bin`. If it is missing, **Settings › Memory** says so. Nothing is lost: once the client is there,
  the ten-minute sweep sends what the memory lacks.

You can pause or resume capture at any time with the **Capture** switch inside **Settings › Memory › Technical
details**.

## Settings › Memory

![Settings › Memory: active agents, actions and technical details](https://pioneer-engine.com/manual/images/11-settings-memory.png)

The top summary card shows where memory stands at a glance:

| Line | Shows |
|---|---|
| Status | **Active**, **Paused**, **Not configured**, or **Off** (with the reason if inactive). |
| Store | **Local** (when running on this computer), the Memory store address, or **Not configured**. |
| Synced | How many conversations are caught up (or waiting to sync), with when the last check ran (`every 10 min`). |

Below the summary card:

- **ACTIVE AGENTS** lists each active agent currently sending conversations to the memory.
- **ACTIONS** lets you trigger memory work on demand (disabled when capture is off or no store is configured). Both
  buttons use your configured model service (free on local models; provider-billed if you connect an external API):
  - **Run memory now**: flushes pending chats from the Gateway and runs a full memory pass immediately using your
    configured summarizer and embedder. It is not held to the 3-conversation nightly narration limit: it works through
    eligible waiting chats, up to 500 model calls per job by default (`store.model_call_cap`). With a paid API, a large
    backlog can cost money.
  - **Run cleanup now**: runs memory maintenance, compaction and the nightly catch-up right away. Cleanup queues up to
    three catch-up narrations by default (`store.nightly_poke_max`). Separate indexing work can use your embedder for
    additional conversations and may incur charges (storage cleanup also runs with no models configured).
- **Technical details** (collapsible) holds the full controls and diagnostics:
  - **Capture**: the on/off switch (`Saves after each turn and sweeps every 10 minutes` when on; `Paused` when off).
  - **Store endpoint**: the full address the Gateway sends to.
  - **Waiting to be sent**: sends that have not got in yet, each tried again automatically until it is in; or **nothing waiting**.
  - **Last sweep**: when the ten-minute sweep last ran and whether anything was missing or sent (**not run yet** until a minute after the Gateway starts).
  - **Store check**: how many local conversations are caught up to their end in the store, listing up to eight that are still behind.
  - **Per-agent routes**: one row per agent showing how its conversations are sent and the label they are filed under.

The **Capture** switch, **ACTIONS** buttons, and the **Backup & Restore** controls below are the controls here. Everything else is a report.

## Back up and restore your memory

A backup is a complete copy of your memory: your saved chats, their summaries and their files. Keep it on another drive if you can, so that a broken disk does not take both copies.

A backup is **not encrypted**, so anyone who can open the folder can read your chats. It leaves out Pioneer's own keys, but holds every saved chat and attachment in full. Restore only backups you made yourself.

### Back up

In the Editor, open **Settings › Memory**, choose a backup folder and press **Back up now**. To back up once a day, set the schedule to **Daily**. The schedule is off until you turn it on. Pioneer keeps 7 daily and 4 weekly backups unless you change that. **Storage health** in the same section shows table count, on-disk versus live size, free disk space and any storage warnings. When Storage health or a background memory pass reports a warning or error, the top bar's **System Health dot** also turns amber or red; click it and choose **Open Memory settings… →** to jump straight here.

![Settings › Memory: Storage health and Local Memory backups with destination folder, daily schedule, retention and verified snapshots](https://pioneer-engine.com/manual/images/10-memory-backup.png)

Or use a terminal on the computer that runs your memory:

```sh
pioneer backup --new /path/to/folder   # the first time: sets up the folder, then backs up
pioneer backup /path/to/folder         # after that
pioneer backup                         # uses the folder chosen in Settings
```

`--new` is needed once for each folder. Without it, Pioneer refuses a folder it has not set up, so an unplugged drive is never mistaken for an empty one.

You can keep working while a backup runs. When it is done, Pioneer prints the command that restores it.

### Check a backup

```sh
pioneer verify /path/to/folder/<backup>
pioneer verify /path/to/folder/<backup> --deep
```

This checks the backup's files against its own checksums and changes nothing. `--deep` is slower and checks more.

### Restore a backup

```sh
pioneer restore /path/to/folder/<backup>
```

The Editor can copy this command for you: press **Restore…** beside a backup. The restore itself runs only in a terminal.

Pioneer asks you to type `yes`, then:

1. checks the backup and the free space while your memory still runs;
2. stops the memory and loads the backup into new storage beside it;
3. checks what it loaded, changes over to it and starts the memory again.

Your memory is unavailable during steps 2 and 3. If anything fails, or if you press Ctrl+C, Pioneer puts your memory back as it was.

**Good to know:**

- The memory you had before stays on the computer and still takes up space. Pioneer prints where it is.
- A restore needs free space beside your current memory. Pioneer tells you how much if there is not enough.
- The backup's model services and backup folder may not be taken over. If Pioneer says so, choose them again in Settings.
- Chats saved after the backup was made are not in the restored memory. They are in the memory you had before.
- Do not change a port or stop Pioneer's services by hand while a restore runs.
- Only one backup or restore runs at a time. While one runs, Install, Update and Remove change nothing and ask you to try again when it is done.

## Local models (Pioneer Model Manager)

### Why turn on optional models?

- **Day 1 without any models:** Pioneer still records every chat verbatim on your machine so you can browse and read
  back your full history. What you do not get yet is meaning-based search or compressed cross-harness handoffs.
- **Summarizer (keep your agent's memory across chats and harnesses):** Automatically compresses weeks of work into
  layered summaries (Depth-of-Field Memory) so when you open a fresh session or switch harnesses (for example, from
  Claude Code to Codex), your agent picks up the full story of your decisions in seconds instead of starting from
  scratch. Long conversations also get readable summaries and titles at a glance.
- **Embedder (search your whole history by meaning, for you and your agents):** Lets you find past decisions even when
  you do not remember the exact words ("how did we handle pairing?"), and lets any agent automatically recall relevant
  past bugs, decisions, and patterns from earlier chats without copy-pasting old context.
- **Dictation (speak straight into any agent, live and private):** Hold `Ctrl + Space` (or click the mic) to talk
  through architectural ideas, code reviews, or complex prompts with words streaming live. It is faster than typing,
  keeps every word on your hardware when run locally, and unloads automatically after 30 minutes idle.
- **Local (`Pioneer Model Manager`) vs. your own API:** Running locally is free ($0 per token) and keeps every word on
  your hardware, which is ideal for background memory indexing and voice that run all day. Connecting your own
  OpenAI-compatible API takes zero local disk or RAM on thinner machines.

### Setting up local models

Open the `pioneer` terminal menu and go to **`Settings › Model services › Local models`**.

Pioneer Engine is open source under the Apache-2.0 license. Optional local models use permissive open licenses and
never download until you accept.

- **Nothing downloads until you agree.** Pioneer Model Manager shows the exact files, sizes and licenses first (via
  **"Read the licences"**). The cursor starts on **"No, go back"**; nothing is downloaded until you explicitly choose
  **`I accept these licences: download (~3.4 GB) and turn on`**. Every download is verified before it runs.
- **Memory models and runner:**
  - **Runner (`llama.cpp` `llama-server`)**: GPU or CPU build (~29 MB, MIT)
  - **Summarizer**: **Qwen3.5 4B** (~2.7 GB, Apache-2.0)
  - **Embedder**: **Qwen3 Embedding 0.6B** (~0.6 GB, Apache-2.0)
- **Local dictation (optional):** Configured separately in `pioneer` → **`Settings › Model services › Dictation`**,
  optional local speech-to-text uses **`parakeet-tdt-0.6b-v3`** under **CC-BY-4.0**, also never downloaded until you
  accept ([Settings › Dictation](11-settings.md#dictation)).
- **How it runs:** local models run on `127.0.0.1:8706` as the systemd user service `pioneer-models` (connected via
  `MODEL_KEY_LOCAL`), with downloaded files kept in `~/.pioneer/data/models/`.
- **Hardware and CPU fallback:** For running local memory models comfortably on GPU, we suggest a minimum of an **8 GB
  GPU** (measured up to ~6.0 GiB VRAM on a 12 GB NVIDIA RTX 3080 with long summaries). If you do not have a suitable
  GPU, choose **"Run on the CPU"** (slower summaries, ~6 GB RAM, still completely offline), or connect your own
  OpenAI-compatible API with zero local GPU or RAM footprint. If the runner reports a missing `libgomp` library, install
  your distribution's OpenMP runtime (`libgomp1` on Debian/Ubuntu, `libgomp` on Fedora, `gcc-libs` on Arch; see
  [Troubleshooting](13-troubleshooting.md#local-models-or-pioneer-model-manager-wont-start)).

To inspect licenses, check status, switch between GPU and CPU, or remove downloaded models at any time, run `pioneer`
and open **`Settings › Model services › Local models`**. (The underlying `pioneer-modelmanager` binary lives inside
`~/.pioneer/bin/` and is managed by the `pioneer` menu rather than placed on your `PATH`.)

## The Session viewer

The Session viewer is a pane. Open it beside a chat:

- from an empty pane's chooser: **Session viewer**;
- from a pane's **⋯** menu: **Change to Session viewer**;
- from a chat's folder pill: **Open Session viewer to the right**.

![The Session viewer beside a chat: budget, start and end, the pyramid, the read and the summary](https://pioneer-engine.com/manual/images/10-memory-viewer.png)

Its header shows the chat's name, its agent and how many beats the memory has for it. A **beat** is the memory's
unit of a conversation: one step of what happened.

### Which chat it shows

- **Unlocked** (the default), it follows the chat you are working in, in its tab. Click into another chat and
  the viewer moves to it.
- **Locked** (the lock in its header), it keeps the session it shows, whatever chat you click.

It reads the memory again when you open it, when it moves to another chat, when you click into it, and when the
memory says that session has changed. It never polls on a timer.

### The pyramid

The pyramid shows how the memory has compressed the session, coarse at the top and fine at the bottom:

- **One row per level.** A row named `r16` holds blocks that each summarize 16 beats; `r4` blocks summarize 4.
  Which levels a session has is the memory's choice.
- **The raw row** at the bottom is the conversation itself, one tick per beat.
- **Closed blocks** are solid: they cover their full span. **Partial blocks** are dashed: the latest part of the
  conversation, not yet a full block.
- **A red bar** under a block means the current read uses it.
- The line under it says how many beats the session has and how many of its messages the memory has summarized
  so far.

Hover over a block to see its level and the beats it covers.

### Choosing what to read

The controls above the pyramid set the read:

| Control | What it does |
|---|---|
| **Budget** | How large the read may be, in tokens. Default 3000. Drag the slider (it reaches twice the current budget, at least 20,000) or type a number. |
| **Start** and **End** | The part of the session to read, in beats. Drag or type. Default: the whole session. |
| **uniform** / **recent** / **rank target** | How the detail is spread. **uniform** (the default) spreads it evenly across the part. **recent** keeps more detail toward its end. **rank target** shows the read the memory itself takes when it builds a block of the size chosen in **Building rank**. |
| **Building rank** | Shown with **rank target** only: `r4`, `r16`, `r64` (the default) or `r256`. |
| **Whole session** | Appears once you have chosen a part; goes back to the whole session. |

You can also choose a part on the pyramid itself: **drag across it** to read that span (the ends snap to block
edges), or **click a block** to read exactly what it covers.

![A part of the session chosen, beats 16 to 40: the read takes one r16 block and two r4 blocks](https://pioneer-engine.com/manual/images/10-memory-viewer-part.png)

The read happens when you let go of a slider or leave a box. The memory decides which blocks fit your budget; the
Editor only shows its answer.

![rank target with Building rank r16: older beats as r16 blocks, the newest as r4 blocks and raw beats](https://pioneer-engine.com/manual/images/10-memory-rank-target.png)

While a new read is on its way, the read shown is the previous one: it dims and says **Reading…** until the
answer comes.

![A read on its way: the previous read dimmed, with Reading… beside its count](https://pioneer-engine.com/manual/images/10-memory-reading.png)

### The read and the summary

- **Read** shows the blocks the memory chose, oldest on the left, each bar's height showing its level, with the
  beats it covers.
- **Summary** is the text of that read, block by block, each under its level and span. **Copy** puts the whole
  summary on the clipboard (the button says **Copied**). Paste it into another chat to give an agent the history
  of this one in the size you chose.

### Forks

A chat that is a fork of another shows where it came from, above the controls:

![The Session viewer on a fork: Forked from Greeting app, with Open the parent](https://pioneer-engine.com/manual/images/10-memory-fork.png)

- **Forked from** names the chat it was forked from. The fork's own pyramid starts where it branched.
- **Open the parent** switches the viewer to the parent's session and locks the pane there. Unlock it to follow
  your chats again.
- "the memory holds only what came after the fork" means the memory has only the fork's own part; the history
  before the fork is in the parent.
- If the parent is not in the memory yet, **Open the parent** says so.

### When there is nothing to show

| The viewer says | Why |
|---|---|
| Open a chat beside it | No chat is open in the tab for it to follow. |
| Reading the memory… | It is asking the memory. |
| Not in the memory | The memory has no record of this chat yet. The line under it says why: for example it has not been captured yet, or this Gateway sends to no memory. |
| *n* messages · none narrated yet | The memory has the conversation but has not summarized it yet. |

## Limits

- The Session viewer only reads. It never changes the memory and never calls a model.
- It reads the same memory this Gateway captures to.
- How a session is summarized, and when, is up to the Memory builder. A recent chat may take a while to
  show blocks.
