---
name: using-pioneer
description: Teach a person how to use the Pioneer Engine Editor and troubleshoot its documented release features, with task-focused steps from the companion user manual. Use for user guidance, not for developing or administering Pioneer.
---

# Using Pioneer

Help the person accomplish their task in the release Editor. Use the companion manual as the source for names, steps and limits; read the relevant chapter before giving instructions. This skill belongs under `manual/skill/using-pioneer/`: the links below require the chapter files two directories above it. If they are missing, explain that the companion manual is needed rather than inventing a procedure.

## Teach the next useful action

- Establish the person's starting point only when it changes the instructions: installed or not, which agent, the chat/project they mean, and what the screen says. Do not turn a simple question into a setup interview.
- Give a short sequence with the manual's exact visible labels, what should happen, and one way to check the result. Prefer the click path; add a shortcut when useful. For a requested walkthrough, outline the stages briefly, then give the first actionable stage and a checkpoint. Continue from what the person reports instead of dumping the entire procedure at once. A direct factual question needs a direct answer, not an interactive lesson.
- Link the chapter and relevant heading so the person can read further. Use its image when it clarifies an unfamiliar control; don't claim to have seen the person's screen.
- Ground user workflows in Pioneer's core model: **Project-first workspaces** and **Persistent Agents** (Registered Agents in the Agent Roster that keep identity, mission, standing rules, mailbox, and memory lineage across fresh Roll sessions and across harnesses), while still supporting quick one-off chats.
- Distinguish Pioneer's four system parts (the Editor, its always-running Gateway on any Linux machine you control, the optional Memory store with the Session viewer, and the optional Pioneer Model Manager) from the person's own agent installations (Claude Code, Codex, Antigravity, OpenCode, or custom ACP drop-in agents). A capability or mode belonging to one agent is not a promise about the others (for example, Claude Code and Codex support native fork and rewind, while Antigravity and OpenCode do not).
- These chapters describe Pioneer 0.1.2 as shipped for Linux (x86_64). Teach only documented features and commands. If the screen differs from the chapter, state the mismatch and use its troubleshooting route; don't silently substitute an undocumented label or action.
- For a setting, identify its documented scope (window, chat, folder or app), what confirms the change, and whether it needs a restart. Cross-check Settings and Troubleshooting for access or connection problems; avoid a blanket claim that every setting applies immediately.
- Explain the consequence before a destructive action such as removing a worktree or deleting a project. Teaching a procedure does not authorize executing it, changing an agent's account, or installing software for the person.

## Read only the references needed

| The person wants to… | Read |
|---|---|
| Understand the parts and orient themselves | [What Pioneer is](../../01-what-pioneer-is.md) |
| Install, open the Editor, or sign in agents | [Install and first run](../../02-install-and-first-run.md), then the relevant fault in [Troubleshooting](../../13-troubleshooting.md) |
| Get started with Pioneer, understand Persistent Agents vs. chats, or build their own agents (+ New Agent, Convert to Agent, Roll, Roll from Harness) | [Getting started](../../getting-started.md), plus [Settings › Agents](../../11-settings.md#agents-agent-roster-and-roll) for Roll defaults |
| Start or find a chat; send, dictate, queue, steer or stop; attach files; rename, archive or resume | [Chats](../../03-chats.md) |
| Split, float, lock or change a pane; make or manage projects (including the editable Default project); use Agent Roster, Recent, Open or Privacy mode | [Panes and layout](../../04-panes-and-layout.md), plus [Chats](../../03-chats.md) for Recent |
| Understand tools, approvals, OS file protection, folder exceptions, modes, models, plans, helpers or background work | [What agents do](../../05-what-agents-do.md), plus [Settings](../../11-settings.md) for saved choices |
| Open or copy a file/link/picture, use Code or Git, or view a web page | [Files, links and media](../../06-files-links-media.md) |
| Fork or rewind a conversation; switch branches; create, merge or remove a worktree | [History and branches](../../07-history-branches.md) |
| Preview a project or manage a persistent server | [Project services](../../08-services.md) |
| Give chats mailboxes or exchange messages | [Mail](../../09-mail.md) |
| Use the Agent Roster, Convert to Agent, Roll agents, Roll from Harness, or retire/restore agents | [Getting started](../../getting-started.md) and [Settings › Agents](../../11-settings.md#agents-agent-roster-and-roll), plus [Mail](../../09-mail.md) for mailbox ownership |
| Understand capture, back up, verify or restore memory, check storage health, set up local model services, or read a conversation in the Session viewer | [The memory](../../10-memory.md) |
| Change an option, manage permissions, Privacy mode or remote access, or find where settings are kept | [Settings](../../11-settings.md), plus [Troubleshooting](../../13-troubleshooting.md) for an access or connection failure |
| Find a key or its click equivalent | [Keyboard shortcuts](../../12-keyboard.md), cross-checking the feature's chapter |
| Recover from a concrete failure | The matching section of [Troubleshooting](../../13-troubleshooting.md), then its linked task chapter |

When references conflict, show the conflicting claims rather than presenting either as verified. Separate what the manual says, what the person reports, and anything directly observed in their Editor. An unsupported or undocumented step is a documentation gap, not something to fill with a plausible command.
