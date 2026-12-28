# 12. Keyboard shortcuts

Every shortcut has a click that does the same thing; nothing is keyboard-only. Press `?` (outside a text box),
or click **?** in the top bar, for a sheet of the 28 main shortcuts:

![The shortcut sheet: the 28 main shortcuts, from Enter to ?](https://pioneer-engine.com/manual/images/12-shortcut-sheet.png)

**Settings › Keyboard** lists the same 28, each with the click that does the same, and Settings' search finds a
key by what it does. This chapter lists those and the keys that work in one place only (a menu, the picture viewer,
the media player).

![Settings › Keyboard: each key, what it does, and the click that does the same](https://pioneer-engine.com/manual/images/12-keyboard-settings.png)

The Editor runs in your browser, so a shortcut works while the Editor's page has focus. Where the browser or your
desktop already uses a key, it may take the key first.

## Anywhere in the Editor

| Key | What it does | The click that does the same |
|---|---|---|
| `Ctrl K` | Open…: find a chat, folder, conversation or action | **Search chats, folders…** in the top bar |
| `Ctrl N` | New chat | **+ New chat** in the left sidebar |
| `Ctrl ,` | Settings | **Settings** in the top bar |
| `Ctrl +` / `Ctrl −` / `Ctrl 0` | All three text sizes larger, smaller, or back to the usual | Settings › Appearance |
| `Ctrl B` | Hide or show the list on the left | the sidebar toggle beside the Pioneer mark |
| `Ctrl Alt 1` … `Ctrl Alt 9` | Go to workspace tab 1 to 9 | a click on the tab |
| `Alt ↑` / `Alt ↓` | The previous or next chat in the list (chats that are running) | a click on a chat in the list |
| `Alt H` | Privacy mode for this window. It only turns it on; click the **Privacy mode** badge to turn it off ([Panes and layout](04-panes-and-layout.md#privacy-mode)) | the eye in the top bar › **Privacy mode for this window** |
| `?` | The shortcut sheet (not while typing in a box) | **?** in the top bar |
| `Esc` | Close what is open: a menu, a dialog, the picture viewer, the shortcut sheet, a pane being moved | the × of what is open |

## Panes

| Key | What it does | The click that does the same |
|---|---|---|
| `Alt \` | Split the pane to the right | the pane's **⋯** › Split right |
| `Alt -` | Split the pane down | the pane's **⋯** › Split down |
| `Alt W` | Close the pane (a chat in it keeps running) | × on the pane |
| `Alt P` | Float the pane above the others, or put it back | the float button in the pane's header |
| `Alt [` / `Alt ]` | The previous or next pane; typing goes to the pane you land on | a click in the pane |

## The chat you are in

| Key | What it does | The click that does the same |
|---|---|---|
| `Esc` | With a message of yours waiting in the queue: takes the latest one back into the box, to edit or hold | Keyboard only |
| `Esc` `Esc` | While the chat works: the first press shows "Esc again to stop all"; a second press within a second stops the turn and its sub-agents, as **Stop** does. Background commands keep running ([What agents do](05-what-agents-do.md)). | **Stop** in the message box |
| `Ctrl End` | Back to the latest message in the chat | the ↓ button over the thread when you have scrolled up |
| `Alt F` | This folder's settings | the folder pill › Folder settings |
| `Alt S` | Shut down this chat: its agent stops, the chat stays | the pane's **⋯** › Shut down |
| `Alt A` | Archive this chat (**Undo** appears in the bar) | the pane's **⋯** › Archive |
| `F2` | Rename this chat (Enter keeps the name) | double-click its name, or **⋯** › Rename |
| `Alt ←` | From a sub-agent's view back to its main chat (`Esc` also works there) | the back button in the sub-agent's view |

`Esc` does one thing per press, in this order: it closes what is open; otherwise it cancels active dictation;
otherwise it takes back your latest queued message; otherwise, on a working chat, it arms the stop. A press that
closed something or took a message back starts the count again, so `Esc` `Esc` never stops a chat by accident
after closing a menu.

## The message box

| Key | What it does |
|---|---|
| `Enter` | Send. While a turn runs, the message waits in the queue. |
| `Shift Enter` | A new line |
| `↑` in an empty box | Bring back your earlier messages in this chat, newest first; `↓` goes newer again, back to an empty box; `Esc` empties the box |
| `Shift Tab` | Switch the agent to its next mode (the mode pill in the box does the same) |
| `/` | The commands menu |
| `@` | Point at a file in the chat's folder. `Tab` completes one part of the path. |
| `Alt U` | Attach images or files (the paperclip; you can also paste or drop them on the box) |
| `Ctrl Space` / hold `Space` | Dictate: hold `Ctrl Space` anywhere in the Editor (configurable in [Settings › Dictation](11-settings.md#dictation)), or hold `Space` outside text boxes (`Shift Space` still scrolls). Inside a message box, a tap of `Space` types a space. `Esc` while listening cancels. |

In the `/` and `@` menus: `↑` and `↓` move, `Tab` or `Enter` choose, `Esc` closes the menu (in the `/` menu it
also empties the box).

## Open… (`Ctrl K`)

| Key | What it does |
|---|---|
| `↑` / `↓` | Move through the results |
| `Enter` | Open the result in the pane you are in (or run the chosen action) |
| `Ctrl Enter` | Open it in a new pane to the right |
| `Tab` / `Shift Tab` | Step through the other actions a result offers |
| `Esc` | Close |

## New chat: choosing a folder

| Key | What it does |
|---|---|
| `↑` / `↓` | Move through the folders |
| `Enter` or `→` | Go into the highlighted folder |
| `Enter` with nothing highlighted, or `Ctrl Enter` | Use the folder you are in |
| `←` or `Backspace` (with the filter empty) | Go up one folder |
| `Esc` | Close |

## A question from an agent

When an agent asks before doing something (a permission question), the question takes the keyboard:

| Key | What it does |
|---|---|
| `1` … `9` | Pick that answer |
| `Tab` / `Shift Tab` | Move to the next or previous answer |
| `Enter` | Give the picked answer |

## The Code view

| Key | What it does |
|---|---|
| `Ctrl S` | Save the file |
| `Ctrl F` | Find. `Enter` finds the next, `Shift Enter` the previous, `Esc` closes. |
| `Ctrl G` | Go to a line |

## Pictures

A picture you click in a chat opens over that chat's pane, with the chat dimmed around it
([Files, links and media](06-files-links-media.md#pictures)). **Open in Code** in its bar opens it in a Code pane
instead. In the viewer:

| Key | What it does |
|---|---|
| `+` / `−` | Zoom in or out |
| `0` | Fit the picture to the viewer |
| `1` | Actual size |
| `←` / `→` | The previous or next picture in this chat |
| `Ctrl C` | Copy the picture to the clipboard |
| `Esc` | Back to the chat (**Back to chat**, or a click on the dimmed chat, does the same) |

## Videos and sounds

In the Editor's player:

| Key | What it does |
|---|---|
| `Space` or `K` | Play or pause |
| `←` / `→` | Back or forward 5 seconds |
| `J` / `L` | Back or forward 10 seconds |
| `Home` / `End` | The start or the end |
| `0` … `9` | Jump to 0%, 10%, … 90% of the way |
| `<` / `>` | Slower or faster |
| `↑` / `↓` | Volume up or down |
| `M` | Mute |
| `F` | Full screen (a video) |
| `Shift ←` / `Shift →` | The previous or next video or sound in this chat |
| `Esc` | Close the viewer |

## Mouse with a key

| Do this | What happens |
|---|---|
| `Ctrl`-click a web link in a chat | It opens in a browser tab instead of the Browser pane |
| `Alt`-click a file link in a chat | The file opens in your own editor (`$VISUAL` if set, else Zed, else your desktop's default) |
| `Ctrl`-click a sub-agent | Its view opens in a pane to the right |
| `Ctrl`-click a service's port or address (Services pane) | It opens in a browser tab instead of the Browser pane |

## Smaller places

- **Rename boxes** (a chat's name, a mailbox's name): `Enter` keeps it, `Esc` cancels.
- **The mail view**: `Esc` closes it while you are in the view.
- **The ports of a project** (Services pane, **Change**): `Enter` saves, `Esc` cancels.
- **Dialogs and menus**: `Esc` closes them.
