# 7. History and branches

A conversation can branch, like code. **Fork** copies a chat so you can try another direction and keep the one you
had. **Rewind** takes a chat back to one of your messages and carries on from there. For the code itself, the
**branch menu** switches Git branches and gives an agent a **worktree**: its own copy of the repository, so several
agents can work on one repository without editing the same files.

## Fork a chat

1. Between turns, right-click the chat in the list, or open the **⋯** in its row or its pane.
2. Click **Fork**.

The fork opens in a new pane beside the original, named "*its name* (fork)". It has the whole conversation, a line
"Forked from *its name* · *when*", and an empty box. Nothing is sent until you write. In the list it sits under the
original.

![A fork, open beside its original](https://pioneer-engine.com/manual/images/07-fork.png)

- The fork knows everything the original said. From here on, the two go their own ways.
- Forking the same chat again makes "*its name* (fork 2)", and so on.
- You can fork a chat that is shut down; the original stays shut down.
- While the chat is working or waiting on you, **Fork** is dimmed, with "after this turn".
- The fork takes a copy of the original's name and icon.

Claude Code and Codex both fork natively: the fork is a real conversation of that agent, in its own records.
Antigravity and OpenCode do not support native forking yet.

## Rewind a chat

Rewind takes a chat back to one of your earlier messages, lets you send it again, as it was or changed, and carries
on from there in the same chat.

1. Between turns, hover one of your messages and click **Rewind to here**.
2. The conversation shows what came before that message, and your message's words come back into the box, with the
   bar "Rewinding to this message". Nothing is sent yet.

   ![Rewinding: the message is back in the box](https://pioneer-engine.com/manual/images/07-rewind-bar.png)

3. Change the words or leave them, and send. **Cancel** puts everything back as it was.

The agent answers from that point. It is the same chat, in the same row and the same pane. A line "Rewound here ·
*when* · Read the earlier branch" marks where it went back, and the agent knows only what came before it.

![After a rewind: the line marking where it went back](https://pioneer-engine.com/manual/images/07-rewound.png)

**Read the earlier branch** opens the chat as it was before the rewind, read-only, in a pane beside it. Nothing is
lost.

While a turn runs, the button reads "Rewind after this turn". Claude Code and Codex both rewind natively. Antigravity
and OpenCode do not support native rewind yet.

## The branch menu

The right half of the folder pill, with the branch's name, opens the branch menu. Code and Git have the same pill.

![The branch menu](https://pioneer-engine.com/manual/images/07-branch-menu.png)

- **Filter branches and copies** narrows the menu as you type.
- **Branches**: the current one first, ticked, with "this folder" and its uncommitted changes. Then the others,
  newest first, each with how far it is behind (↓) and ahead (↑), its age, "merged" when it has nothing of its own,
  and "in *copy*" when a worktree has it checked out.
- **New branch from here…**: type a name and press `Enter`. The folder moves to the new branch, and your uncommitted
  changes come with it.
- **Copies of** *the repository*: its worktrees ([below](#worktrees-a-copy-for-each-agent)), and **+ New
  worktree…**.
- **Compare with…**: pick a branch, and a Git view opens beside the chat on the commits on either side.
- **Show history**: a Git view of this branch's history only. **All branches**, in the view's bar, shows every branch
  again.

### Switching branch

Pick another branch to switch the folder to it.

- **With uncommitted changes**, it asks first: "Switch *folder* to *branch*?". **Bring them to** *branch* keeps them
  in the folder. **Put them aside on** *this branch* stashes them; when you come back to this branch, the menu offers
  "*n* files put aside" with **Bring back**.
- **While an agent is working in the folder**, or waiting on you, it says so and offers **Wait for it** (the switch
  happens as soon as the agent stops) or **New worktree on** *branch* **instead**, which leaves the folder as it is.
- **A branch checked out in a worktree** opens that worktree beside the chat instead; nothing switches.

## Worktrees: a copy for each agent

A worktree is a second copy of a repository's files, on its own branch, in its own folder. Edits made there don't
change the files in your main folder, and the copies share one Git repository. A worktree isolates Git files and
branches, and turning on **OS file protection** in **Settings › Permissions** (optional and off by default in Pioneer
0.1.0; see [What agents do](05-what-agents-do.md#os-file-protection) and [Settings](11-settings.md#permissions)) adds
a Linux kernel file boundary around that worktree and any folder exceptions you grant. All four built-in agents work in
worktrees. When the work is done, you merge its branch back and remove the copy.

### Start a chat in its own copy

1. Click **+ New chat** and pick a Git folder.
2. Choose **In a new worktree**.
3. Type the new branch's name, for example `feature/hourly-view`, and pick the branch it starts **from** (the
   folder's current one at first). The copy goes in a folder beside the repository, named after the last part of the
   branch: `<repository>-worktrees/hourly-view`.
4. Pick the agent.

![A new chat in a new worktree](https://pioneer-engine.com/manual/images/07-worktree-new.png)

The chat starts in the copy. Its folder pill shows the copy's name and branch, with "worktree of *the repository*"
beside them:

![The chat's pill: the copy, its branch, and the repository it belongs to](https://pioneer-engine.com/manual/images/07-worktree-pill.png)

If the folder name is taken, the copy gets a number (`hourly-view-2`). **+ New worktree…** in the branch menu makes
a copy without starting a chat.

### Copies in the list

A copy has no folder row of its own. In the **Folders** view, a line under its repository counts the copies that need
you, those with a chat, uncommitted changes or unmerged commits: "1 copy", or "2 copies · 1 merged". Click it to show
each copy with its branch, its badges (uncommitted changes, ↑ commits ahead) and its chats. Merged copies with nothing
uncommitted and no chats are grouped under "merged (*n*)".

![A repository's copy in the list, with its chat](https://pioneer-engine.com/manual/images/07-worktree-list.png)

A worktree that Claude Code made by itself shows too, marked "Claude Code".

## Finishing a copy

All of this happens on your machine: nothing is pushed and no pull request is made.

Open the branch menu from any chat in the repository or the copy. Each copy has **Open** (its newest chat, or its Git
view if it has none), **→** (the same, in a pane to the right), **Review changes**, **Merge…** and **Remove…**. A
copy's Git view has the same three under "worktree of *the repository*".

![The copies in the branch menu](https://pioneer-engine.com/manual/images/07-copies-menu.png)

### Review changes

Opens a Git view on "Review *branch* against *the branch it came from* · *n* commits on it": only those commits in
the history, and the whole change on the right. **Review against another branch** in its bar picks another base;
**Whole change** comes back from a single commit.

![Reviewing a copy's branch against main](https://pioneer-engine.com/manual/images/07-copy-review.png)

### Merge

**Merge…** shows the branch, the branch it goes into (the one it came from, which you can change), and how many
commits it brings. Only commits are merged; the copy's uncommitted changes stay where they are.

- Merging needs a clean folder where the target branch is checked out, and no agent working there. If not, the dialog
  says why and **Merge** is grayed; **Open Git** shows you the changes.

  ![Merge waiting for a clean folder](https://pioneer-engine.com/manual/images/07-merge.png)

- When it can, **Merge** merges and says "Merged *branch* into *branch* in *folder*'s folder: *n* commits", with
  **Remove the worktree…** beside **Close**.
- If the branches conflict, the merge is undone: "Merging stopped: *n* file conflict, so it was undone", with the
  files listed. The folder is as it was.
- For a copy made outside Pioneer, Git doesn't record which branch it came from: the dialog asks you to choose one.

### Remove

**Remove…** deletes the copy's folder. It never deletes uncommitted work:

- With uncommitted files in the copy, or an agent working there, it says "*copy* can't be removed yet" and offers
  **Open Git** instead of **Remove**.
- If the branch has commits that aren't merged, it says so and keeps the branch, with them; only the folder goes.

  ![Removing a copy whose branch isn't merged yet](https://pioneer-engine.com/manual/images/07-remove.png)

- For a merged copy, it shows how much space the folder takes, and an unticked **Also delete the branch**.

The copy's row stays in the list, marked "worktree removed", with its chats and their whole history.
