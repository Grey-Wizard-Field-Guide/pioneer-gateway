# 8. Project services

A project service is a server an agent runs for your project: a dev server, a preview of a web page, a docs
viewer. The Gateway runs it, gives it a port from the project's own range and keeps its log. It belongs to the
project, not to the chat that asked for it, so it keeps running when that chat stops or shuts down.

You see and manage a project's services in the **Services** pane.

## Ask an agent for a service

Ask in plain words, in a chat that is in a project:

> Run a preview server for this folder as a project service.

The agent starts it with the `pioneer` tool. In the chat the call shows as a tool card, with the service's state,
its port and **Open in Services**:

![A service call's card in the chat: the preview running on port 8363, with Open in Services](https://pioneer-engine.com/manual/images/08-services-card.png)

You don't have to ask every time. All four built-in agents (Claude Code, Codex, Antigravity and OpenCode) have the
`pioneer` tool, and each chat is told when it opens to start servers with it rather than as a background command.

### Why not a background command

An agent can also leave a server running as a background command in its own chat. Nothing in the Editor can stop
such a command, it keeps the chat from counting as idle, and its port is whatever the agent picked
([What agents do](05-what-agents-do.md)). Builds, test runs and other short jobs stay ordinary commands.

## The `pioneer` tool

Every chat the Gateway runs is given an MCP server called `pioneer`. It has six calls:

| Call | What it does |
|---|---|
| `service_start` | Run a server for this project. Takes a name, a command, a folder (the chat's folder if left out) and whether it needs a port. |
| `service_list` | This project's services: state, port, address, folder, who asked. |
| `service_logs` | The end of a service's log: 50 lines unless the agent asks for more. |
| `service_restart` | Restart a service on its port, for example after a rebuild. |
| `service_stop` | Stop a service. It stays listed, stopped, and keeps its port. |
| `host_exec` | Run a one-off command directly on the host, outside OS file protection. Always asks for your explicit approval before anything runs. |

For the five service calls, the agent's own approval settings apply as they do to any tool (and when OS file protection
is enabled, Pioneer asks if a service needs access outside its project). `host_exec` runs a direct host command outside
OS file protection: it never runs automatically and always waits for your approval in the chat or the **Approval Tray**.

What `service_start` does:

- **The chat must be in a project.** Otherwise the call fails and the agent is told to ask you to add the chat
  to a project.
- **The command reads its port from `$PORT`**, for example `python3 -m http.server $PORT`. It runs in your login
  shell.
- **The answer waits for the server.** The call returns once the port takes connections, or once the process
  ends, and says which. After a minute with no answer on the port, it says the service is still starting.
- **Same name, same folder: same service.** The command is updated and the service restarts on the same port.
- **Same name, another folder: a second copy.** Two chats working in two copies of a repository (worktrees) can
  each run their own copy. Each copy gets its own port from the project's range.
- **A port by number.** An agent may ask for a particular port. It gets it if the port is in the project's range
  and free. Otherwise it gets another, and the answer says why.
- **No port.** A service that needs none, such as a file watcher, can be started without one.

### OS file protection on services

When OS file protection is enabled in [Settings › Permissions](11-settings.md#permissions) (optional and off by default
in Pioneer 0.1.4), project services run under the same Linux file boundary as the agents that start them. Each service
can read and write inside its project folder and any folder exceptions you have granted, and can never read Pioneer
secrets (`~/.pioneer/secrets`), Gateway state (`~/.pioneer/data/gateway`), or protected home folders such as `~/.ssh`,
`~/.aws` and `~/.gnupg`.

## The Services pane

Open it in any of three ways:

- **Open in Services** on a service card;
- **Services** in an empty pane's chooser;
- **Change to Services** in a pane's **⋯** menu.

It shows the services of its tab's project.

![The Services pane: a stopped service and a running one, opened to show its command, address, folder, startup menu and log](https://pioneer-engine.com/manual/images/08-services-pane.png)

**The header** names the project and how many services it has. On the right are its range of ports and
**Change**.

**Each service** takes two lines:

- a dot and its state: **running** (green), **starting** (yellow), **exited** with its exit code (red), or
  **stopped** (gray);
- its name and its port;
- **Restart** and **Stop** while it runs, **Start** and **Remove** once it has stopped;
- its folder, the chat that asked for it (click to open that chat to the right), and how long it has been up or
  how long ago it stopped.

**The port is a link.** Click it to open the service in a Browser pane beside the Services pane. `Ctrl`-click
(or `Shift`-click) opens it in a browser tab instead.

![The preview opened from its port: the Browser pane beside Services shows the page at 127.0.0.1:8363](https://pioneer-engine.com/manual/images/08-services-browser.png)

**Click a service's row** to open it:

| Line | What it says |
|---|---|
| Command | The command it runs. |
| Address | `http://127.0.0.1:<port>/`, a link that opens like the port. |
| Folder | The full path of the folder it runs in. |
| Asked | When, and by which chat. |
| Service | The name of the system service it runs as. |
| On startup | What happens after a computer or Gateway restart: **Resume last known state** (default: brings the service back if it was running cleanly before, leaves it stopped if you stopped it or it exited with an error), **Always start** (starts automatically on boot), or **Never start** (always stays stopped until you start it). |
| Log | The last 12 lines of its output. **Open log** shows up to 400 lines; **Show less** goes back. |

The buttons take effect within a few seconds. **Remove** takes the service off the list and deletes its record and
its log.

A service that ends by itself shows **exited** with its code and stays stopped. Nothing restarts it. Its log
usually says why it ended.

### Across all projects

Switch the **Services** pane's scope toggle from **Current project** to **All projects** to list every project's
services, grouped by project. The header shows the whole pool of ports instead of one project's range. Services of a
deleted project that were not stopped are listed under its old name, marked "(deleted)".

## Ports

Every project gets its own range of ports from one pool.

- **The pool** is `gateway.service_ports` in `~/.pioneer/config`, written `"first-last"`. Unset, it is 8720 to 8899.
  The Gateway reads it when it starts.
- **A project's range** is given with its first service: the next free block of 20 ports from the pool. When the
  range is full, the project gets another block.
- **Change a project's range** with **Change** in the Services header. Type a range such as `8440-8459`, or several
  separated by commas, and press `Enter`. `Esc` leaves it as it was.
- **No two services share a port.** Ports used by another service, ports something on the computer already
  listens on, and the Gateway's own port are skipped.
- **A service keeps its port** across Stop and Start, Restart, and a new request with the same name and folder.

## What keeps a service running

A service runs as a systemd user service of your own, apart from the chat and from the Gateway:

| What happens | The service |
|---|---|
| You press **Stop** in the chat, or `Esc` `Esc` | Keeps running |
| The chat shuts down, by you or because it sat idle | Keeps running |
| The Gateway restarts or is updated | Keeps running. The Gateway finds it again when it starts. |
| The computer restarts | Follows its **On startup** choice: **Resume last known state** (default), **Always start**, or **Never start** |
| You press **Stop** or **Remove** in the Services pane | Stops |
| An agent in the same project calls `service_stop` | Stops |

An agent sees and manages only the services of its own projects. A chat that is in two projects puts a new
service in both.

## Deleting a project

When you delete a project (right-click its tab, **Delete project…**), the same question offers to stop its
services:

![The Delete project question, with "Stop its 2 services as well" unticked](https://pioneer-engine.com/manual/images/08-services-delete-project.png)

- **Unticked (the default):** the services keep running. The **Services** pane's **All projects** view lists them under
  the project's old name.
- **Ticked:** each of the project's services is stopped and removed. A service that is also in another project
  stays, in that project only.

## Where services are kept

The Gateway keeps its services as plain files in its data folder, under `services/<project>/`: one record per
service (`.toml`) with its log beside it (`.log`). In a standard install that is `~/.pioneer/data/gateway/services/`.

## Limits

- Services run on Linux through systemd. `systemctl --user` must work for your user.
- The link opens `http://127.0.0.1:<port>/`. Which address the server itself listens on is up to its command.
- Agents can stop and restart services but not remove them. Removing is yours, in the Services pane.
