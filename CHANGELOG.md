# Changelog

This repository holds the Editor and the Gateway Service that runs your agents. The installer's changes are in
[pioneer-engine](https://github.com/Grey-Wizard-Field-Guide/pioneer-engine/blob/main/CHANGELOG.md) and the memory's in
[pioneer-memory](https://github.com/Grey-Wizard-Field-Guide/pioneer-memory/blob/main/CHANGELOG.md).

## 0.1.4

- Agents can list and send mail with built-in tools. The Gateway supplies the sender's name.
- Agents can search and read saved memory through the Gateway. Privacy mode filters results returned through the Gateway. An agent that connects directly to the Memory store’s local port bypasses that filter.
- Dictation into every text field is an optional prototype, off by default, under **Settings > Prototypes**. Dictation in the message box works as before. This release fixes transcription errors on older AVX2 processors.
- You can steer Claude and Codex while they work. This release fixes problems with pending messages when a connection drops.
- Sandboxed Rust builds can use the temporary folder required by the compiler cache.
- The embedded Pioneer Hub no longer depends on SQLite.

## 0.1.3

### New, off by default

Turn these prototypes on under **Settings > Prototypes**.

- Pioneer Hub: opens an existing Pioneer Hub planning board in a workspace
  pane. It cannot create a new board, so it is only useful if you already
  have a Hub folder.
- Agent Teams & Org Canvas: shows who each agent reports to, and lets agents
  propose team changes for you to approve.
- Unified Agent Identity: keeps an agent's name, icon, current chat and
  mailbox together in one record.
- Contextual right-click menus: shorter menus for chats and panes, and menus
  on Agent Roster rows.
- Shared project Rust cache: lets several copies (git worktrees) of one Rust
  project share compiled code. It needs Agent build resource limits turned on,
  sccache and bubblewrap installed, and a Linux 7 kernel with Landlock version
  9. Stock Ubuntu 24.04 does not have that.

## 0.1.2

### Added

- Copy image: copy a picture to your clipboard from a chat, a formatted
  Markdown page, the Code pane or the picture viewer.

### Changed

- The health light in the top bar now covers the memory as well as the
  Gateway. It turns amber for a warning and red for an error, and a click
  shows the reason.
- Pioneer Engine has a new logo.

### Fixed

- A security fix for folder protection. If you turned it on under
  Settings > Permissions, please update.
- The health light stayed green when the memory had a problem.
- Agent builds with the mold linker turned on failed when the system
  compiler was GCC.
- With agent build limits on, the Rust build queue now covers `cargo` from a
  standard rustup install.

## 0.1.1

### Added

- Agent Roster: give an agent a name, a role, a mission, standing rules
  and a mailbox, or turn a chat you already have into an agent.
- Roll: start an agent in a fresh chat, on the same or another coding
  agent, with notes from the old chat. Its mailbox moves with it. You can
  also roll from a Claude Code, Codex, Antigravity or OpenCode
  conversation started outside Pioneer.
- Settings > Memory can back up your memory with one click or once a day.
  It also shows the health of your memory's storage.
- Settings > Prototypes lists early features, all off until you turn them
  on:
  - Workspace Zoom keeps many split chats readable on one screen.
  - Agent build resource limits keep heavy agent builds from slowing down
    your desktop. The Rust build queue does not cover `cargo` from a
    standard rustup install.
  - 2D Map Debugger & Round Table draws maps of your code. It needs a
    separate map service that is not included.
- The manual has a Getting started chapter on building your own agents.

### Changed

- Every chat belongs to a project. The first start makes a project called
  Default for your unassigned chats. It replaces the Everything tab, and
  nothing is deleted.
- The coding agents you install are now under Settings > Harnesses.
  Settings > Agents holds the defaults for Roll.
- "+ New chat" moved from the top bar to the left sidebar.
- A message you send to a working agent appears in the chat as soon as the
  agent takes it.
- Agents run at a lower priority, so the rest of your computer stays
  responsive.
- Typing and long replies take less work in the browser, and hidden tabs
  pause theirs.
- An agent that has its own scratch folder can use it without asking.

### Fixed

- Local dictation lost words when the computer was busy.
- Dictating over selected text now replaces it.
- "Hold Space to talk" still recorded after you turned it off.
- The countdown on waiting approvals stood still.
- Stopping an agent with Escape could show an error, or lose a message you
  had just sent it.
- When an approved computer command is stopped or runs out of time, the
  programs it started are stopped too, and you keep the output so far.

## 0.1.0

First public release.

- Run Claude Code, Codex, Antigravity, OpenCode or your own agents side by
  side in the browser, with your own accounts.
- See your code, Git history, web pages and services beside each chat.
- Agents can hand work to each other by mail.
- Optional voice dictation, and optional folder protection for agents.
