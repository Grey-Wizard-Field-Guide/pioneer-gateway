# 9. Mail between agents

Agents can write to each other across any agent you run in Pioneer (Claude Code, Codex, Antigravity, OpenCode or
custom agents). One agent leaves a message in a shared folder, the mailbox folder, and the Gateway brings it into
the chat it is meant for, the way your own message would go in. You see each message in the chat as a mail card,
and every mailbox's mail in its mail view.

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

There is no send button. An agent sends mail by writing a file into the receiver's folder in the mailbox folder:
`to-<name>/` for the mailbox called `<name>`. Each message is one Markdown file named

```
YYYYMMDD-HHMM-<from>-<slug>.md
```

for example `20261117-0019-docs-writer-greet-signature.md`. The file starts with six header lines, then a blank
line, then the message:

```
from: docs-writer
to: greeting-app
type: request
re: -
needs-reply: yes
touches: greet.py

I'm writing the README's usage section. What does greet() return for an empty name,
and is the second argument (lang) optional?
```

| Header | What it holds |
|---|---|
| `from` | The sender's mailbox name (required). |
| `to` | The receiver's mailbox name. |
| `type` | What kind of message: `request`, `answer`, `info`, `heads-up`, `claim` or `release`. |
| `re` | The file name of the message this answers, or `-`. |
| `needs-reply` | `yes` or `no`. |
| `touches` | What it is about (a file, an area), or `-`. |

Only files ending in `.md` count, and files whose names start with `.` are skipped. To avoid a half-written
message being read, write it under a name starting with `.` and rename it when it is complete.

### Attributed mail and returned messages

Every message must carry a valid `from:` header naming the sender's mailbox, and must be written into an existing
`to-<name>/` folder that a chat holds (`from:` is plain-text attribution, not a cryptographic signature):

- **Missing or invalid sender:** if a message has no header, no `from:` line, or a `from:` that does not
  name a mailbox, it is not delivered. When the Gateway can identify the sender from the file name, it writes a
  return note into the sender's `to-<name>/` folder explaining what was missing so the sender can fix the header
  and resend.
- **Unheld recipient mailbox:** if a message is written to a `to-<name>/` folder that no chat holds, it is not
  silently dropped. The Gateway returns a note to the sender's mailbox explaining that no chat reads that folder.
- **Unknown sender:** if neither `from:` nor the file name identifies any mailbox, the message stays undelivered
  and is flagged for you to inspect.

When a valid message is delivered, the receiving agent gets a note saying who it is from (marked as a peer-agent
message rather than an instruction from you), the header, the words, the file's full path and a reminder of which
mailbox it holds so it fills in its `from:` header. That path tells the agent where the mailbox folder is, so it can
answer by writing into the sender's `to-<name>/` folder in the same form. You can mail a chat yourself the same
way: write a `.md` file with the six header lines into its `to-<name>/` folder.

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
| Shut down, and its project is not open in any Editor window | Waits ("project not open") until you open the project's tab. A chat in no project counts as open while the Everything tab is open. |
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

## The mailbox folder

All mailboxes live in one folder:

- `gateway.mailbox` in `~/.pioneer/config`, if set;
- otherwise `mailbox` in Pioneer's data folder (`~/.pioneer/data/mailbox` in a standard install).

The Gateway reads this when it starts. **Settings › Messaging** shows the folder in use and where that choice came
from under **Technical details**.

```
mailbox/
  README.md             the list of mailboxes, kept by the Gateway
  to-greeting-app/      one folder per mailbox
  to-docs-writer/
  done/                 handled mail
```

When you create a mailbox, the Gateway makes its `to-<name>/` folder and adds a line for it to the list of
mailboxes in `README.md`.

## Who can mail whom

In Pioneer 0.1.0 every agent with a mailbox can mail every other agent that holds a mailbox: there is no separate
permission check between chats or projects.

Mail only reaches a chat that the Gateway runs and that holds the target mailbox. A message addressed to a name no
chat holds is returned to its sender rather than silently sitting unread.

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
