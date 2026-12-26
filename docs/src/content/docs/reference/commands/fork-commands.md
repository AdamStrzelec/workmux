---
title: "Fork commands"
description: Commands that exist only in the AdamStrzelec/workmux fork
---

These commands are not part of upstream workmux. `hunk`, `ports` and `team` have
their own pages: [hunk](/reference/commands/hunk/), [ports](/reference/commands/ports/),
[team](/reference/commands/team/).

| Command      | Use it to                                                      |
| ------------ | -------------------------------------------------------------- |
| `snapshot`   | Save a worktree's files and go back to them later              |
| `handoff`    | Print a note for whoever takes over the worktree               |
| `history`    | Search and read local Claude Code conversations                |
| `consult`    | Ask another model about files or the branch diff               |
| `collisions` | See which files are being changed in several worktrees         |
| `guard`      | See which worktrees changed protected files, and block a merge |
| `enforce`    | Block plain `git` commits and pushes on protected branches     |
| `audit`      | See who ran which state-changing command                       |
| `errors`     | See recent panics and failed commands                          |
| `cleanup`    | See and close what agents left running, see who uses memory    |
| `provider`   | Check programs that tell `cleanup` who owns a process          |

`guard`, `enforce` and safety profiles prevent mistakes. They are not a security
boundary: anyone who can edit the config or the repository can get around them.

## Global config

`guard`, `consult`, `cleanup`, `providers` and `safety_profile` are read only from
`~/.config/workmux/config.yaml`, so a project cannot switch them off. Everything
here is optional and off by default.

```yaml
guard:
  protected_paths: [".env*", "secrets/**", "*.pem"]
  review_command: "workmux consult --review" # run before `workmux merge`
  snapshot_before_send: true # snapshot before `workmux send`
  snapshot_before_run: true # snapshot before `workmux run`
  snapshot_keep: 20 # keep only the newest N per branch
consult:
  command: "llm -m some-model" # reads the prompt on stdin, prints the answer
  max_bytes: 200000 # cap on files and diff sent
safety_profile: safe # trusted (default), safe or review-only
```

## snapshot

```bash
workmux snapshot save before-refactor
workmux snapshot list
workmux snapshot restore <id>
workmux snapshot prune --keep 5
```

Saves tracked, modified and untracked files, but not ignored ones. The branch, the
index and the history stay as they are. Snapshots are local refs under
`refs/workmux/snapshots/`.

`restore` first saves the current state as `before-restore`, so it can be undone. It
restores files only; `--reset-branch` also moves the branch back, and is refused on
protected branches. Untracked files created after the snapshot are kept.

## handoff

```bash
workmux handoff
workmux handoff --prompts 5
```

Prints Markdown with the branch, its base, commits, uncommitted changes and changed
files. `--prompts N` adds the last N prompts typed to Claude in this worktree. Read the
note before sharing it, because prompts can contain secrets.

## history

```bash
workmux history search "payment webhook"
workmux history show <id> --last 50
```

Searches the current worktree's conversations; `--all` covers every project. It is a
plain, case-insensitive text search. Messages are printed unfiltered, including any
secrets pasted into them.

## consult

```bash
workmux consult "Is this safe to run twice?" -f src/job.rs --diff
workmux consult --review
```

Builds a prompt from the question, files and branch diff, and pipes it to
`consult.command`. **That sends your code to whatever service the command uses.** Files
matching `guard.protected_paths` are left out, but a secret in any other file is not.

`--review` exits with 0 only when the answer starts with `APPROVE`. An empty diff or a
failing command counts as a rejection.

## collisions

Lists files changed in two or more worktrees of the repository. With
[`team.dir`](/reference/commands/team/) set it also lists branches that several users'
agents work on. Exits with 2 when it finds something. The dashboard header shows the
same count.

## guard

Lists worktrees that changed a file matching `guard.protected_paths`, and exits with 2
when there are any. A pattern without `/` matches a file name at any depth; one with `/`
matches the path from the repository root. Files ignored by git are not seen.

`workmux merge` checks the same list and refuses to merge such a branch. Pass
`--allow-protected` after reviewing the files. With `guard.review_command` set, merge
also runs that command with the diff on stdin and stops if it fails; `--skip-review`
skips it.

## enforce

```bash
workmux enforce install --branches main,release
workmux enforce status
workmux enforce uninstall
```

Installs `pre-commit`, `pre-merge-commit` and `pre-push` hooks for all worktrees of the
repository. By default they protect `main`, `master` and the default branch. Existing
hooks from other tools are never overwritten: `install` stops instead. The fork's own
repository uses `scripts/install-fork-hooks`, so `install` refuses there.

Bypass once with `WORKMUX_ALLOW_PROTECTED=1 git commit ...`. The hooks do not cover
fast-forward merges or workmux's own commands. For real enforcement use branch
protection on the server.

## audit

```bash
workmux audit --last 50
workmux audit --team
```

Shows the time, user, action, project, branch and result of commands that change state.
Arguments and prompts are never logged. Plain `git` commands are not covered. With
`team.share_audit: true`, entries are also written to the team directory and `--team`
reads everyone's.

## errors

Shows recent panics and failed commands from a local journal. Running it also clears the
dashboard's indicator of unseen panics.

## cleanup

```bash
workmux cleanup
workmux cleanup --min-age 60
workmux cleanup --json
```

Lists test runners, browsers and dev servers that outlived the agent that started them,
then the memory used by each tmux pane, service and scope. This command only reports.
Linux only for now.

| Section        | What it contains                                                                                                                                     |
| -------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------- |
| Left behind    | Tools whose pane is closed, test workers and piped browsers whose parent is gone, unused dev servers in a deleted directory                          |
| Check yourself | Dev servers without connections, servers and browsers that something may still use, detached test runs, leftovers that did not come from a tmux pane |

Processes younger than `--min-age` minutes (10 by default) and processes of systemd
services are skipped. Other programs left by a closed pane are not listed, because they
may be daemons started on purpose.

"No connections" describes this moment only. A dev server that nobody has open in a
browser right now is listed too.

### Close processes

```bash
workmux cleanup close          # everything under "Left behind", after asking
workmux cleanup close 4121     # one process from either section
```

Each process is checked again right before it is closed and skipped if anything changed.
It gets 10 seconds to exit, then it is killed together with the processes it started.

### Clean up automatically

```bash
workmux cleanup timer install
workmux cleanup timer status
workmux cleanup log
workmux cleanup timer remove
```

A systemd user timer runs `workmux cleanup auto` every five minutes. By default it only
logs what it would close. Without systemd, run the same command every five minutes in
another way. The rules are in the global config:

```yaml
cleanup:
  auto_close: false # default; true closes processes
  grace_minutes: 10 # default; how long they must stay left behind
  idle_server_minutes: 60 # unset by default
```

`idle_server_minutes` also covers dev servers in open panes: a server is closed after that
many minutes without connections, unless an agent is working in its pane or worktree.
Connections are checked once per run, so a short visit between two runs is not noticed.

Time counts only while runs follow each other. After a pause of more than 15 minutes, for
example when the machine slept, it starts from zero.

workmux knows only tmux panes and systemd units. To add another tool that runs
processes, connect an owner provider.

### Limit the memory of a window

```bash
workmux cleanup limit            # memory of each window and its largest commands
workmux cleanup limit --json
workmux cleanup limit install    # watch the windows in the background
workmux cleanup limit remove
```

Works in tmux on Linux. Set the limit in the global config first:

```yaml
cleanup:
  window_limit_gb: 8 # unset by default: no limit
  window_limit_close: false # default; true closes commands
```

The limit covers all panes of a window together. When a window stays above it in two
checks in a row, workmux takes the command that uses the most memory, together with
everything that command started. By default it only writes `would close` to
`workmux cleanup log`. With `window_limit_close: true` the command gets 3 seconds to exit
and is then killed, even if the agent is still using it.

Agents, the shell of each pane, workmux and tmux servers are never closed. An agent is
recognised by its name or by its status hooks. If the agent itself uses the memory,
nothing is closed. Commands smaller than 5% of the limit are left alone too.

Windows are checked every 10 seconds, and every second when one is above 80% of its
limit. A very fast command can go over the limit in between, so leave some memory free.
Only windows of the default tmux server are
watched. Config changes apply without a restart. After replacing the workmux program, run
`workmux cleanup limit install` again.

The sidebar can show the memory of each window next to this limit. See
[Memory and dev servers](/guide/sidebar/#memory-and-dev-servers).

The limit is not a cgroup limit on purpose. In our tests the kernel killed the agent
together with the large process, because the agent asked for memory at that moment.

## Owner providers

An owner provider is any program that tells `cleanup` which processes belong to a tool
workmux does not know. It only describes them. workmux alone decides what they mean and
what to close.

### Connect one

1. Copy [`examples/owner-provider.py`](https://github.com/AdamStrzelec/workmux/blob/adam/examples/owner-provider.py)
   and change how it recognises processes. Any language works.
2. Check it: `workmux provider check --command /path/to/your-provider`
3. Add it to `~/.config/workmux/config.yaml`:

```yaml
providers:
  owners:
    - name: myrunner
      command: /path/to/your-provider # run with `sh -c`
      timeout_secs: 5 # default
```

`workmux provider list` shows what is configured and `workmux provider check myrunner`
tests it again. A project's `.workmux.yaml` cannot add providers.

### Input

One JSON document on standard input:

```json
{
  "protocol": 1,
  "verb": "list",
  "processes": [
    {
      "pid": 4121,
      "started": "88123",
      "parent": 1,
      "name": "node",
      "unit": "myrunner-42.scope"
    }
  ]
}
```

| Field      | Meaning                                                                                            |
| ---------- | -------------------------------------------------------------------------------------------------- |
| `protocol` | Version of this format. Fail unless it is `1`                                                      |
| `verb`     | Fail unless it is `list`                                                                           |
| `pid`      | Process ID. Only processes of the current user are sent                                            |
| `started`  | Start time in clock ticks since boot (field 22 of `/proc/<pid>/stat`). It tells a reused PID apart |
| `parent`   | Parent process ID                                                                                  |
| `name`     | Short process name. Arguments are not sent, because they may contain secrets                       |
| `unit`     | systemd scope or service, or `null`                                                                |

### Output

One JSON document on standard output:

```json
{
  "protocol": 1,
  "owners": [
    {
      "id": "42",
      "label": "Nightly tests",
      "state": "finished",
      "pids": [4121]
    }
  ]
}
```

| Field   | Meaning                                                                                   |
| ------- | ----------------------------------------------------------------------------------------- |
| `id`    | Unique within the reply                                                                   |
| `label` | Name shown to people                                                                      |
| `state` | See below                                                                                 |
| `pids`  | PIDs from the request, each under one owner. Their descendants are included automatically |

| State      | Say it when                                | Effect in `cleanup`                             |
| ---------- | ------------------------------------------ | ----------------------------------------------- |
| `working`  | The process is needed                      | Not listed                                      |
| `idle`     | The owner is there but does nothing        | Only dev servers without connections are listed |
| `unknown`  | It is yours, but you cannot tell           | Listed under "Check yourself" when detached     |
| `finished` | The owner is done and nothing waits for it | Listed under "Left behind"                      |

Leave out processes that are not yours. When you cannot answer, exit with a non-zero code
and explain it on standard error.

### What workmux does with it

- If any provider fails, times out or breaks this format, nothing counts as left behind.
  Otherwise its working processes could look abandoned.
- A provider cannot mark a process of an open pane or of a systemd service as finished.
- If two providers claim the same process, the most protective state wins.
- A debugging browser, or a dev server with connections, stays under "Check yourself" even
  when it is `finished`.

## Safety profiles

`safety_profile` limits what this user's workmux may do.

| Profile       | Blocked in workmux                                                                                   | Denied to Claude when workmux starts it                                                         |
| ------------- | ---------------------------------------------------------------------------------------------------- | ----------------------------------------------------------------------------------------------- |
| `safe`        | `hunk` commands that discard work or rewrite history, `merge --allow-protected`, `enforce uninstall` | `git push`, `merge`, `rebase`, `reset --hard`, `clean`, `gh pr merge`, edits to protected files |
| `review-only` | The same, plus `merge`, `remove` and `rebase`                                                        | The same, plus `git commit` and `git checkout`                                                  |

Both also remove Claude's permission bypass. If the global config is invalid,
`review-only` applies until it is fixed.
