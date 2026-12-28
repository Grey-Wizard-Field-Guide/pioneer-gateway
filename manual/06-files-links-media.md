# 6. Files, links and media

Everything an agent names or makes opens inside the Editor: files in Code, web pages and PDFs in a browser pane,
pictures and videos in a viewer over the chat. This chapter shows where each one opens and what you can do with it
there.

## File links

A file the agent names in its reply, or on a card, becomes a link when it is a file in the chat's folder:

![File names in a reply, drawn as links](https://pioneer-engine.com/manual/images/06-links.png)

| You do | What opens |
|--|--|
| Click a code or text file | The file in **Code**, beside the chat, at the line if the agent gave one (`src/weather/api.py:12`). |
| Click a web page (`.html`) or a PDF | The page in the **browser pane** beside the chat, served from the chat's folder. |
| Click a picture, a video or a sound | The viewer over the chat ([below](#the-picture-viewer)). |
| `Alt`-click any file link | Opens the file on the Gateway machine in your own editor, at the line: the program the Gateway's `VISUAL` environment variable names, else Zed, else your system's default program for the file. |
| `Ctrl`-click a file link | The file in a new tab of your browser. |
| Right-click a file link | **Open**, **Open to the right**, **Copy link** (copies the full path). |

A path that isn't a file in the folder stays plain text.

### Edit cards

When the agent changes several files in one step, as Codex often does, the card says "Edit 3 files" and names each
file. Opened, each change has its file's name and its own `+` and `−` counts:

![One edit that changed three files](https://pioneer-engine.com/manual/images/06-edit-card.png)

Click a file's name to open it, as it is now, in Code. Another file opens as a second tab in the same Code pane.

## The Code pane

Code shows a folder: a tree on the left and the open files on the right, in tabs. Open it from an empty pane, from
**Change to Code** in a pane's menu, or from **Open Code to the right** in a chat's folder menu. The tree is described
in [Panes and layout](04-panes-and-layout.md#codes-file-tree).

- **Text and code** open in an editor with colors, find and **Go to line**. `Ctrl S` saves. If the file changes on
  disk while it is open, a bar says "changed on disk" and offers **Reload**.
- **Markdown** opens formatted, with its headings, lists, links and pictures. **Text** switches to the source to edit
  it, and **Formatted** switches back. A link to another file in the folder opens that file in Code; a web link
  opens in the browser pane. Right-click any local inline picture to choose **Copy image**.

  ![A README opened formatted in Code](https://pioneer-engine.com/manual/images/06-code-markdown.png)

- **Pictures** (PNG, JPEG, GIF, WebP) open fitted to the pane, with their size in pixels and on disk. **Fit** (`0`)
  and **Actual size** (`1`) switch the zoom; the wheel zooms, a drag pans, and `←` `→` step through the folder's
  pictures. Click **Copy** in the preview bar or right-click the picture (**Copy image**) to copy it to your
  clipboard. An SVG has **Image** and **Text**. When an agent changes a picture, Code shows the new one.
- **Videos and sounds** play in Code, in the Editor's own player.
- **PDFs** open in the browser pane beside Code.
- **Other files**, such as an archive or a font, say "is a binary file" and offer **Open in your editor**.

## The Git pane

Git shows a folder's repository: the branch, the files changed and the history.

![The Git pane: a change, an untracked file, and the history](https://pioneer-engine.com/manual/images/06-git.png)

- **Staged**, **Changes** and **Untracked** list each file with its status letter and line counts. Click a file to
  see its change; **Open in Code** opens it.
- **History** draws the commits as a branch graph, each with its branches, author and age. Click a commit to see what
  it changed.
- **Since check-in** and **Last few minutes** switch the file heat, as in Code.
- The branch menu in the pane's header switches and compares branches and manages worktrees
  ([History and branches](07-history-branches.md)).

Git in Pioneer shows and compares; it doesn't commit. Ask the agent to commit, or use **Request check-in** under the
chat ([What agents do](05-what-agents-do.md#usage-and-check-in)). To review a worktree's whole branch, see
[History and branches](07-history-branches.md#review-changes).

## Pictures

When an agent makes or reads a picture (Codex's image generation, Claude reading a screenshot, a tool that returns
screenshots), it shows on the step's card, at most 220 pixels high, with its size:

![A picture Codex made, on its card](https://pioneer-engine.com/manual/images/06-image.png)

A tool that returns several pictures shows them in one row that scrolls sideways ("5 images").

### The picture viewer

Click any picture in a chat, whether an agent made it, you sent it, or a file link points to it. It opens over that
chat's pane; your other panes stay as they are.

![A picture opened over its chat](https://pioneer-engine.com/manual/images/06-image-overlay.png)

- The wheel zooms toward the pointer, a drag pans and a double-click fits it again.
- `←` and `→` step through this chat's pictures.
- **Copy** (or `Ctrl C`, or right-click -> **Copy image**) copies the picture to your clipboard as a clean PNG (the
  button briefly shows `Copying…`, then `Copied`).
- **Open in Code** opens it in Code beside the chat.
- `Esc`, **Back to chat**, **×** or a click on the dimmed chat around it closes the viewer.

### Copying pictures

You can copy any local PNG, JPEG, WebP, or GIF picture straight to your system clipboard from four places:

- **Chat messages and tool cards:** right-click an inline picture or thumbnail and choose **Copy image** (or **Copy**).
- **Formatted Markdown in Code:** right-click an inline picture and choose **Copy image**.
- **Code image preview:** click **Copy** in the preview toolbar, or right-click the picture and choose **Copy image**.
- **The picture viewer:** click **Copy**, right-click the picture (**Copy image**), or press `Ctrl C`.

Pioneer normally redraws the picture as a clean PNG, which removes embedded metadata such as EXIF and makes pasting
reliable across Linux apps on both Wayland and X11. If a PNG can't be redrawn, the original file is copied as it is.
External cross-origin web images are not copied directly.

## Video and sound

A video (`.mp4`, `.webm`, `.mov`, `.mkv`, `.m4v`) or sound (`.mp3`, `.wav`, `.ogg`, `.flac`, `.m4a` and others) that
a chat names plays over the chat in the Editor's own player:

![A video playing over its chat](https://pioneer-engine.com/manual/images/06-video.png)

| Key | What it does |
|--|--|
| `Space` or `K` | Play and pause |
| `J` / `L` | Back or forward 10 seconds |
| `←` / `→` | Back or forward 5 seconds |
| `Home` / `End` | The start or the end |
| `0` to `9` | Jump to that tenth of the way through |
| `<` / `>` | Slower, faster |
| `↑` / `↓` | Volume |
| `M` | Mute |
| `F` | Full screen (video) |
| `Shift ←` / `Shift →` | The chat's previous or next video or sound |

Drag along the bar to scrub. **Open in Code** plays it in Code beside the chat; **Open in your editor** hands it to
your own program.

## The browser pane

Web pages open inside the Editor, in a browser pane beside the chat you clicked in:

![A page from the chat's folder, open in the browser pane](https://pioneer-engine.com/manual/images/06-browser-pane.png)

- **A web link** in a chat opens in the browser pane to the right of that chat. The next link opens in the same pane.
  If the chat has no browser pane beside it, one opens.
- **←**, **→** and **↻** go back, forward and reload. Type an address, or a file in the pane's folder, in the bar and
  press `Enter`.
- **Open in a browser tab** opens the page in a real tab of your browser. `Ctrl`-click a link to do that straight
  away.
- **Pages and PDFs from the chat's folder** open the same way, served by the Gateway.
- A page can go full screen, for example a video's own full-screen button.
- With two chats stacked, each opens its links in the browser pane beside it. A locked browser pane keeps its page,
  and links open in a new pane instead.
- Browser panes come back where they were, on the same pages, after a reload.

Some sites refuse to be shown inside another page. A link to one, or to a site on the list in **Settings › Chat ›
Open in their own tab**, opens in a tab of your browser and the panes stay as they were. The list starts with
github.com, google.com and a few others; you can change it ([Settings](11-settings.md)).

### Pages Codex shows

Codex supports inline HTML visualizations. When Codex shows an HTML page it made, a chip appears in its reply ("Codex
showed: *name* · Open beside"). When the turn ends, the page opens by itself in the browser pane beside the chat. A
page in the chat's folder always may; **Settings › Harnesses › Codex › Details › Pages outside the chat's folder** decides
which other pages may. A page that no longer exists says "file not found".
