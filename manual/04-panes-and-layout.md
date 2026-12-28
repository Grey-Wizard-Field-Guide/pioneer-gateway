# 4. Panes and layout

The Editor's working area is made of panes. Here you arrange them: split them side by side or one above the other,
float them like windows, lock what they show, and keep a separate set for each project in its own tab. This chapter
also covers the two-strip top bar, the list on the left, the Open box and Privacy mode.

Each browser window keeps its own layout, and the Gateway remembers it across reloads and restarts.

## Panes

A pane shows one thing: a chat, **Agent Roster**, **Code**, **Git**, **Browser**, **Settings**, the **Session viewer**
or **Services**.

![A chat and Code side by side](https://pioneer-engine.com/manual/images/04-split.png)

### Split, change and close

- **Split right** (`Alt \`) or **Split down** (`Alt -`) opens an empty pane beside the focused one. Find them in the
  pane's **⋯**, or right-click the pane's header.
- **An empty pane** says **Show something here**. Open a chat or folder from its search (`Ctrl K`), click a
  folder's **Start new** or **Get recent**, pick a kind of pane from its tiles, or drag a chat onto it from the list.
- **Change to…** shows another kind of pane in the same place: **Change to Git**, **Change to Code** and so on.
  **Show another…** picks another chat, or another folder for Code and Git. **Clear view** empties the pane.
- **Close pane** (`Alt W`, or **×**). A chat keeps running and stays in the list.
- **Drag the divider** between two panes to share the room differently.

![A pane's ⋯ menu](https://pioneer-engine.com/manual/images/04-pane-menu.png)

When there is more than one pane, the focused one has a blue border. `Alt [` and `Alt ]` move the focus between
panes. The list, the Open box and New chat all open into the focused pane.

### Open a chat where you want it

- **Click** a chat in the list: it opens in the focused pane.
- **Drag** a chat from the list onto a pane. On its middle, it replaces what the pane shows. Near an edge, the half it
  will take lights up, and it opens there in a new pane.
- **Right-click** a chat in the list and choose **Open to the right** or **Open below**.

One chat can be open in several panes, tabs and windows at once. They all stay in step.

### Move a pane

Drag a pane by its header onto another pane's edge. Or choose **Move pane…** in its menu and click the half of
another pane where it should go. Dropping it on a pane's middle swaps the two. The bar at the top, "Moving a pane",
has an **×** to cancel.

### When there isn't room

When the pane area is too small to give each pane at least 380 × 240 pixels, the panes become tabs over one pane.
They go back side by side when there is room. Anything you open from a click, such as a link, a fork or a chat from
the Open box, becomes the shown tab.

## Lock a pane

A locked pane keeps what it shows while you click around. Click the lock in the pane's header, or choose **Lock
pane** in its menu. The lock turns amber.

![A locked pane: the lock is amber](https://pioneer-engine.com/manual/images/04-lock.png)

While it is locked:

- Anything that would change what it shows, such as a chat clicked in the list, the Open box's `Enter`, New chat or a
  chat dropped on its middle, only shakes the lock. Nothing opens and nothing starts.
- To open something beside it instead, press `Ctrl Enter` in the Open box, or drop the chat on the pane's edge.
- **Change to…**, **Show another…** and **Clear view** are dimmed: "unlock the pane to change what it shows".
  **Split**, **Move pane…**, **Float pane** and **Close pane** still work, and a moved or floated pane stays locked.
- A web link from the chat beside a locked browser pane opens in a new browser pane.

Click the lock again, or choose **Unlock pane**. The lock is kept across reloads.

## Float a pane

A floating pane sits above the others, like a window. Click **Float pane** in the pane's header, choose it in the
pane's menu, or press `Alt P`.

![The Code pane floating over the chat](https://pioneer-engine.com/manual/images/04-float.png)

- **Move it** by dragging its header. **Resize it** from any edge or corner. It stays inside the pane area.
- **Put it back** with the same button, now **Put back**, or `Alt P`. It returns beside the pane it came from.
- Float as many panes as you like. The one you click comes to the front.
- Anything that opens beside a chat in a float, such as a link, a fork or **Split right**, opens inside the float,
  which grows to make room.

## The top bar

Two strips run across the top of the Editor:

- **Top bar (row 1):** The Pioneer Engine mark, the sidebar toggle (`Ctrl B`), **Pioneer Engine**, the search box
  (**Search chats, folders…**, `Ctrl K`), the clickable **System Health dot** (green when Gateway and Memory are
  healthy, amber while reconnecting or on a Memory warning, red when disconnected or on a Memory error; click for the
  status popover with **GATEWAY**, **MEMORY**, **ACTIVITY**, and **Open Memory settings… →**; expands into a live pill
  such as `1 waiting · 1 chat working` with a hover popover when chats are active), the **Privacy mode** eye, **?** for
  keyboard shortcuts, and the notched **Settings** cog (`Ctrl ,`).
- **Tab strip (row 2):** A full-width row holding your project tabs and **+** to add or reopen projects.

## Tabs and projects

The full-width tab strip under the top bar holds your project tabs. On a fresh install, Pioneer starts you in one
ordinary **Default** project tab that you can rename, add folders to, or delete like any other project. Each project
gets its own tab, with its own panes and a list of its folders' chats.

A tab shows a blue dot while one of its chats works, a green dot when one has finished, an amber count of chats
waiting on you, and an uncommitted Git warning bar with **Δ** when a folder has unsaved changes. `Ctrl Alt 1` to
`Ctrl Alt 9` go to the first nine tabs. Drag a tab to reorder the row. When the row is full, **»** lists the other
tabs.

### Make a project

1. Click **+** at the end of the tab row, then **+ New project…**.
2. Give it a name.
3. Click **+ Add folder** and pick each folder that belongs to it.
4. Click **Save**.

![Making a project](https://pioneer-engine.com/manual/images/04-new-project.png)

The project opens in a new tab. A folder you add comes in clean, with **Start new** and **Get recent**. **Get recent**
finds earlier chats for that folder, and **Add to this project** brings one in.

![A new project's tab](https://pioneer-engine.com/manual/images/04-project-tab.png)

- **Change a project:** right-click its tab to open its menu (**Add folder…**, **Edit project…**, **Rename**,
  **Mark private**, **Close tab** and **Delete project…**). You can also drag a folder from the list onto the tab.
- **Close a tab:** right-click the tab and choose **Close tab**. The project stays; **+** opens it again.
- **Delete a project:** **Delete project…** in the tab's menu. Its tab closes in every window. Its folders and chats
  are not deleted from disk and remain findable through **Search** (`Ctrl K`) and **Recent**. If the project has
  services running, it offers to stop them too ([Services](08-services.md)).
- **Remove a chat from a project:** in that project's tab, the chat's menu › **Remove from this project**. It leaves
  this tab only, with **Undo**; a running chat keeps running.

A folder can be in several projects; its chats then show in each of them.

## The list

The list on the left shows the tab's folders and their chats.

![The list: a chat with its helpers working under it](https://pioneer-engine.com/manual/images/04-list.png)

- **At the top:** Row 1 switches between **Folders**, **Recent** ([Chats](03-chats.md#recent-earlier-conversations)),
  the archived-chats box icon, and the **Harnesses ▾** multi-select filter (when a filter is active, a strip below
  shows active filters with **Clear**). Row 2 holds **+ New chat** (`Ctrl N`) beside **Add folder**.
- **A folder row** has its name, branch and number of chats. Under a Git folder, a line such as "1 copy" opens its
  worktrees ([History and branches](07-history-branches.md#copies-in-the-list)).
- **A chat row** has the chat's icon, its name and a line that starts with the agent: "claude · now", "· working",
  "· waiting on you", "· 2 agents working", "· shut down", or how long ago it was last active. On the right, a turning
  ring while it works, an amber dot while it waits on you, and a green dot when it has finished something you haven't
  seen.
- **Under a chat**, the helpers and background commands it started are listed while they work. Finished ones fold
  into "*n* done"; click it to see them, or **clear** to take them off the list. Their cards stay in the conversation.

Right-click a chat, or hover it and click **⋯**, for its menu ([Chats](03-chats.md#the-chats-menu)).

`Alt ↑` and `Alt ↓` step to the previous and next running chat. Drag the list's right edge to widen it, and
double-click the edge to put it back. `Ctrl B`, or the sidebar toggle beside the Pioneer mark, hides and shows the
list.

### Right-click in a pane

Right-click in a chat for the pane's menu. With text selected, **Copy** comes first. On a file link: **Open**, **Open
to the right** and **Copy link**. On a web link: **Open**, **Open in a browser tab** and **Copy link**. `Shift` +
right-click gives the browser's own menu.

## Agent Roster

The **Agent Roster** pane keeps your Registered Agents in one folder-grouped directory alongside their role, mission,
standing rules, mailbox and attached sessions. Open it from **Agent Roster** in the sidebar, from an empty pane's
chooser, or from a pane's **⋯** menu (**Change to Agent Roster** / **Open Agent Roster to the right**).

![The Agent Roster pane: folder-grouped directory on the left and the selected agent's mission, standing rules, session pedigree and Roll actions on the right](https://pioneer-engine.com/manual/images/04-agent-roster.png)

- **Convert an existing chat:** right-click any unregistered chat in the list and choose **Convert to Agent…** to give
  it a name, role, core mission, standing rules and optional mailbox.

![Convert to Agent: turning an existing chat into a Registered Agent with name, role, mission, standing rules and optional mailbox](https://pioneer-engine.com/manual/images/04-convert-to-agent.png)

- **Roll a Registered Agent:** click **Roll** in the Agent Roster (or **Roll agents** in the chat's **⋯** menu) to
  start a fresh session on the same or another AI provider with a carried-over memory handoff while keeping mailbox
  ownership continuous.

![Roll dialog: choosing the AI provider, memory handoff depth and standing rules before starting a fresh session](https://pioneer-engine.com/manual/images/04-roll-agents.png)

- **Roll from Harness:** click **Roll from Harness** in the Agent Roster toolbar to browse external CLI conversations
  from Claude Code, Codex, Antigravity or OpenCode read-only and roll one into a Registered Agent.

![Roll from Harness: browsing external CLI conversations read-only and rolling one into a Registered Agent](https://pioneer-engine.com/manual/images/04-roll-from-harness.png)

For a full step-by-step walkthrough of creating, converting, rolling and organizing Persistent Agents, see [Getting started](getting-started.md). For Roll defaults, see [Settings › Agents](11-settings.md#agents-agent-roster-and-roll).

## Code's file tree

The **Code** pane's tree opens one folder at a time, so no folder is too big.

![Code's tree: lines, file icons and heat](https://pioneer-engine.com/manual/images/04-code-tree.png)

- **Tree lines** join each file to its folder.
- **Icons:** a folder icon for each folder, and a small badge for each file type (PY, M↓, PDF, GIT and so on).
- **File heat:** a changed file has an orange background, stronger for a bigger change, and its folders warm with it.
  The line above the tree counts the change ("1 file · +3 −2"). **Since check-in** shows every change since the last
  commit; **Last few minutes** shows only recent ones, fading over five minutes. A commit puts everything back to
  plain. Git and the review have the same switch.
- Files Git ignores are dimmed.
- **Filter files** finds files anywhere in the tree and lists them flat.
- **right ⇥** moves the tree to the other side, and **«** folds it away.

In a project with several folders, Code can show them all as roots of one tree: choose **This project's folders**
when it asks which folder to show.

## The Open box

`Ctrl K`, or the **Search chats, folders…** box in the top bar, finds anything: chats (archived ones too), folders and
earlier conversations. It also runs commands, such as **New chat here** and **Keyboard shortcuts**.

![The Open box finding an archived chat](https://pioneer-engine.com/manual/images/04-open-box.png)

Type part of a name. `Enter` opens it in the focused pane; `Ctrl Enter` opens it in a new pane to the right; `Tab`
shows more actions.

## Privacy mode

Privacy mode hides private details in one browser window, so you can share that window on a call or a stream. It
changes only what the window shows: your agents, your files and the memory see everything as before.

To turn it on, press `Alt H`, or click the eye in the top bar to turn Privacy mode on for this window. A purple
**Privacy mode** badge replaces the eye. To turn it off, click the badge and switch it off. Each window has its own
switch, and a reload keeps it.

![A window with Privacy mode on: paths and folder names are hidden](https://pioneer-engine.com/manual/images/04-privacy-mode.png)

In a window that is on:

- Paths show as ‹path› and file names as ‹file›.*ext*. Your username, home folder, this machine's name and your
  tailnet's machines are hidden.
- Email addresses, phone numbers and IP addresses are hidden. Local addresses show as ‹local›:*port*.
- Keys and passwords are hidden when they look like one: a value given to a name such as `password=` or
  `API_KEY:`, a known key prefix, or a long random string. A short password standing on its own is not
  recognized; add anything Privacy mode misses to **Settings › Privacy mode**.
- Words you list in **Settings › Privacy mode** show as ‹name›, or as the word you choose.
- Private projects are absent: their tab, folders, chats, mail and services. Mark a project private from its tab's
  menu (**Mark private**) or with the **Private** switch when you edit it. A private project's tab shows a lock in a
  window that is off.
- Code is read-only.
- Desktop notifications are masked too, while any window is on.

![The Privacy mode menu, from the badge](https://pioneer-engine.com/manual/images/04-privacy-mode-menu.png)

**Privacy mode settings…** in the same menu opens **Settings › Privacy mode** ([Settings](11-settings.md#privacy-mode)).
