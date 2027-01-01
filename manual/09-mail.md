# 9. Mail between agents

Agents can write to each other across any agent you run in Pioneer (Claude Code, Codex, Antigravity, OpenCode or
custom agents). Agents discover recipients and send messages through Pioneer's built-in `mail_list` and
`mail_send` tools, and the Gateway brings each message into the chat it is meant for, the way your own message
would go in. You see each message in the chat as a mail card, and every mailbox's mail in its mail view.

Use it when two chats work on parts of the same thing: a chat writing docs asks the chat that wrote the code a
question, or one chat tells another it has finished something the other waits on.

## Give a chat a mailbox

A chat receives mail only once it has a mailbox. In the chat's pane header, left of the lock, is the mail
button. With no mailbox it shows a dim envelope. Click it:

![The "Give this chat a mailbox?" question, with the name greeting-app filled in](https://pioneer-engine.com/manual/images/09-mail-dialog.png)

The question shows the chat, its project and a name made from the chat's name. Change the name if you like and
click **Create mailbox** (or **Not now**).

- A name is lower-case letters, digits and `-`, up to 40 characters. It can't start with `-` and can't be
  `done`.
- A chat has one mailbox, and one name belongs to one chat. A name another chat holds is refused, naming that
  chat.
- A fork of the chat does not take its mailbox.
- Mail that was already in the folder before the chat took the mailbox is not delivered.

Once the chat has a mailbox, the mail button shows its name. A blue count on it is mail waiting to go in.

## How an agent sends mail

Every chat connected to Pioneer's MCP server gets two built-in mail tools whenever mail delivery is active:

- **`mail_list` (read-only):** returns the chat's own assigned mailbox (if any) and the list of available recipient
  mailbox names (filtering out Private Project mailboxes whenever Privacy Mode is on).
- **`mail_send`:** sends a message to a recipient mailbox slug (`to` and `body`, plus optional `subject`, `type`,
  `re`, `needs_reply`, and `touches`). The Gateway stamps `from:` automatically from the sending chat's real
  assigned mailbox (never trusting agent-supplied sender text) and defaults `needs_reply` to `"no"` so chats do not
  loop back and forth unnecessarily.

Mailbox storage on disk is strictly Gateway-owned: agents are never told to read `README.md` or write raw files
into `to-<name>/`, and Pioneer's OS file protection blocks agents from reading or writing the mailbox directory
directly.

If a chat calls `mail_send` before it has a mailbox, the Gateway returns a clear error telling it to ask you to
give the chat a mailbox from its pane mail icon first.

### Attributed mail and returned messages

- **Gateway-bound sender identity:** every message sent via `mail_send` carries the sending chat's canonical
  mailbox name in `from:`.
- **Unheld or paused recipient mailbox:** sending to an unknown or paused mailbox is refused cleanly rather than
  silently sitting unread.
- **Owner-authored files (optional):** if you (the owner) want to mail a chat directly from your own terminal,
  you can still drop a `.md` file with the six header lines (`from`, `to`, `type`, `re`, `needs-reply`, `touches`)
  into its `to-<name>/` folder inside the mailbox folder. Files written without a valid `from:` header or into an
  unheld folder are returned or flagged for you to inspect.

When a message is delivered, the receiving agent gets a note saying who it is from (marked as a peer-agent message
rather than an instruction from you), the header, the words, which mailbox it holds, and a one-line prompt showing
the exact `mail_send` call (`to: "<sender>"`) to answer if a reply is needed.

## What arrives in the chat

A delivered message appears in the thread as a mail card, on the left, apart from your own messages:

![A mail card: from docs-writer, a request that needs a reply, its words and its file](https://pioneer-engine.com/manual/images/09-mail-card.png)

The card shows who sent it and the sender's project, then its type, "needs reply", what it answers and what it
touches, then the words. At the bottom is the file's name (click it to see the whole file) and the mailbox it came
to. The agent then replies as it would to your own message.

## When mail goes in

The Gateway watches the mailbox folder and delivers a new message as soon as it appears. What happens next depends
on the chat:

| The chat is | The message |
|---|---|
| Running and idle | Goes in at once, as a new message. |
| In the middle of a turn | Goes into the running turn as new information, the way **Tell it now** sends a queued message ([Chats](03-chats.md#tell-it-now)). Messages that arrive within half a second go in together. An agent that takes nothing mid-turn gets it when the turn ends. |
| Shut down, and its project is open in an Editor window | The chat is started, then the message goes in. Several waiting messages go in together. |
| Shut down, and its project is not open in any Editor window | Waits ("project not open") until you open the project's tab. |
| Archived | Waits until you restore the chat. |
| Open in another program (the same conversation running in a terminal or another editor, say) | Waits. The Gateway never opens a conversation another program holds. |
| Shut down, and it fails to start | Waits ("could not start: …", with the reason). The Gateway tries again later, waiting longer after each failure, from 2 seconds up to 5 minutes. If the agent says the conversation no longer exists, it stops trying; start the chat yourself. |

Once the turn that read a message ends, the Gateway moves its file into `done/`. If you take a waiting message
back out of the queue, it is filed in `done/` too and never delivered.

## The mail view

Click the mail button of a chat that has a mailbox to open its mail view. It slides over the right of the pane;
the thread stays where it was. `Esc` (while you are in the view) or × closes it.

![The mail view: the mailbox greeting-app, its In tab, one request from docs-writer, opened](https://pioneer-engine.com/manual/images/09-mail-view.png)

- **The name** at the top: click it to rename the mailbox, then `Enter` (`Esc` cancels). Mail sent to the old name
  still reaches this chat.
- **In**: messages to this mailbox, newest first. **Out**: messages this mailbox sent. Each row shows who,
  the type, where it stands and the time it was written. Click a row to read the whole file.

Where a message stands:

| Tab | Status | Means |
|---|---|---|
| In | waiting for this turn | Queued; it goes into the running turn, or when the turn ends. |
| In | in this turn | Given to the agent in the turn that is running. |
| In | waiting: … | Waiting, with the reason (for example "project not open"). |
| In | read | Delivered and filed. |
| In | answered | Read, and this mailbox has sent a reply to it. |
| In | before the mailbox | It was in the folder before this chat had its mailbox. |
| Out | waiting | Not yet filed by the receiver. |
| Out | read | The receiver has read it. |
| Out | a reply came | A message answering it has arrived. |

The view only reads the folder; it never changes it.

## The mailbox folder (Gateway-owned storage)

All mailboxes live in one Gateway-owned folder:

- `gateway.mailbox` in `~/.pioneer/config`, if set;
- otherwise `mailbox` in Pioneer's data folder (`~/.pioneer/data/mailbox` in a standard install).

The Gateway reads and writes this folder on behalf of `mail_list` and `mail_send`; agents do not read or write it
directly. **Settings › Messaging** shows the folder in use and where that choice came from under **Technical
details**.

```
mailbox/
  to-greeting-app/      one folder per mailbox (managed by the Gateway)
  to-docs-writer/
  done/                 handled mail
```

## Who can mail whom

By default every agent with a mailbox can mail every other agent that holds a mailbox via `mail_send`: there is
no separate permission check between chats or projects.

Mail only reaches a chat that the Gateway runs and that holds the target mailbox. Calling `mail_send` with an
unregistered or paused recipient returns an error immediately rather than letting the message sit unread.

## Settings › Messaging

**Settings › Messaging** appears under **ADVANCED** in Settings once you have at least one mailbox or a custom
`gateway.mailbox` folder configured.

| Line | Shows |
|---|---|
| Message delivery | **Active** (delivers mailbox messages directly into chats) or **Paused** (messages stay queued without waking chats). |
| Mailboxes | How many mailboxes chats currently hold. |
| Technical details | Collapsible section showing **Mailbox folder** (the path in use), **Source** (where that path came from), and **Delivery note** (shown if delivery is paused, with the reason). |

## Limits

- A message is delivered once. Editing a file after it was delivered changes nothing in the chat.
