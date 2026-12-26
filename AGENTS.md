# Working on this fork

This is `AdamStrzelec/workmux`, a fork of [raine/workmux](https://github.com/raine/workmux).
Most of the code and docs come from upstream, and we keep merging its releases.
Where this file and an upstream document disagree, this file wins.

| Name            | What it is                                                |
| --------------- | --------------------------------------------------------- |
| `adam`          | Main branch of the fork. Base for every branch and PR.    |
| `main`          | Read-only mirror of `upstream/main`. No commits of ours.  |
| `origin`        | `AdamStrzelec/workmux`, the only remote we push to.       |
| `upstream`      | `raine/workmux`. Fetch only.                              |

## Do not

- **Do not install upstream builds over ours.** `brew install`, `cargo install workmux`,
  `scripts/install.sh`, mise and Nix all fetch upstream, which lacks every fork
  feature. `workmux update` did the same, so it is disabled here.
- **Do not squash or rebase an upstream merge.** Git then loses the shared history
  and every later update conflicts again on the same lines.
- **Do not run `just release` or push `v*` tags.** `RELEASE.md` is upstream's process.
- **Do not delete, move or reformat upstream files** to tidy up. Each such change
  comes back as a conflict in the next merge. Put fork notes in fork-only files.
- **Do not run `workmux setup --yes`** on a machine with customised skills. It
  replaces them without asking.

## Making a change

1. `scripts/install-fork-hooks` once per clone. The hooks block commits on `main`
   and pushes to upstream.
2. Create a worktree from `origin/adam`. Never work directly on `adam`.
3. Commit with explicit paths, not `git add -A`.
4. Open a PR into `adam`. In a fork `gh` may target upstream, so always pass the repo:
   `gh pr create --repo AdamStrzelec/workmux --base adam`.
5. Merge when CI is green, then remove the branch and the worktree.

## Updating from upstream

```bash
git fetch origin && git fetch upstream
git log --oneline origin/adam..upstream/main   # what is new
git worktree add -b merge-upstream ../workmux__worktrees/merge-upstream origin/adam
cd ../workmux__worktrees/merge-upstream
git merge upstream/main
```

Resolve conflicts, keeping the behaviour listed under "Differences from upstream".
A merge without conflicts can still break the fork: look for duplicate key
bindings, changed config keys and files that upstream moved or split. For
`Cargo.lock` take upstream's version (`git checkout --theirs Cargo.lock`) and let
cargo add our dependencies. Then run the checks below, push, open a PR and merge
it with a merge commit:

```bash
gh pr merge <number> --repo AdamStrzelec/workmux --merge
```

Refresh the mirror afterwards: `git push origin upstream/main:main`.

## Build and test

`CONTRIBUTING.md` covers the normal setup (`just check`, `just itest`). CI runs the
same: "Full checks" and "Python tests". On a machine without a C compiler, build in
Docker. Create the image once:

```bash
docker build -t workmux-build --build-arg UID="$(id -u)" - <<'EOF'
FROM rust:1.98-trixie
ARG UID
RUN apt-get update && apt-get install -y --no-install-recommends tmux python3-venv git procps zsh fish && rustup component add clippy rustfmt
RUN python3 -m venv /opt/venv && /opt/venv/bin/pip install -q pytest pytest-xdist pyyaml pyte
ENV PATH=/opt/venv/bin:$PATH
RUN useradd -u "$UID" -m -d /tmp/home2 -s /bin/bash tester; : > /etc/profile
EOF
```

Run cargo from the worktree root. These are the Rust checks CI runs:

```bash
git_dir="$(git rev-parse --path-format=absolute --git-common-dir)"
mkdir -p ~/.cache/workmux-cargo
docker run --rm --init -u "$(id -u):$(id -g)" -e HOME=/tmp/home -e CARGO_HOME=/cargo \
  -v ~/.cache/workmux-cargo:/cargo -v "$PWD:$PWD" -v "$git_dir:$git_dir:ro" -w "$PWD" \
  workmux-build bash -c 'mkdir -p /tmp/home && cargo fmt --check &&
    cargo clippy --all-targets --locked -- -D warnings && cargo test --locked'
```

`--all-targets` matters: without it clippy skips the test code and CI fails later.

Integration tests need `target/debug/workmux` (`cargo build`) and run on a copy of
the tree. Without `CI=true` the first-run font question blocks the dashboard tests:

```bash
docker run --rm --init -u "$(id -u):$(id -g)" -e HOME=/tmp/home -e CI=true -v "$PWD:/src:ro" \
  workmux-build bash -c 'mkdir -p /tmp/home /tmp/wt/target/debug && cd /src &&
    tar c --exclude=./target --exclude=./.git --exclude=./docs . | tar x -C /tmp/wt &&
    cp target/debug/workmux /tmp/wt/target/debug/ && cd /tmp/wt &&
    python -m pytest -p no:cacheprovider -q -n 6 tests'
```

After editing `docs/`, run `bun run format` and `bun run format:check` there.

Test the TUI in a separate tmux server (`tmux -L <name>`) with its own `HOME`, never
in the user's session.

## Install

With a compiler: `cargo install --path .`. Otherwise run `cargo build --release` in
Docker and swap the binary. A running binary cannot be overwritten, but it can be
replaced with `mv`:

```bash
cp ~/.cargo/bin/workmux ~/.cargo/bin/workmux.previous   # keep a way back
workmux sidebar off
cp target/release/workmux ~/.cargo/bin/workmux.new
mv ~/.cargo/bin/workmux.new ~/.cargo/bin/workmux
workmux sidebar on
```

## Differences from upstream

These are deliberate. Keep them when merging, even where upstream docs say otherwise.

- Dashboard: `Space` opens the shortcut menu and `v` selects worktrees; upstream
  selects with `Space`. `x` opens the run tools menu in the Worktrees tab.
- Dashboard: a new worktree starts from the default branch unless `base_branch` is
  set. `workmux add` still uses the current branch.
- Without `worktree_dir`, a new worktree joins the directory that most existing ones
  live in, and falls back to `<project>__worktrees`.
- `workmux init` leaves an existing `.workmux.yaml` unchanged instead of failing.
- `projects` in the global config accepts a list of repos for the picker as well as
  upstream's mapping to personal configs.
- Sidebar: toggling it off affects only the current session, and missing sidebars
  are restored automatically.
- Sidebar: shows memory and dev servers per agent and in a footer. `m` opens the
  menu that switches each item on and off.
- `workmux update` is disabled, and the update notice points here.
- Extra commands: `hunk`, `ports`, `team`, `files`, `history`, `consult`, `handoff`,
  `snapshot`, `collisions`, `guard`, `audit`, `errors`, `enforce`, `cleanup`,
  `provider`. See
  `docs/src/content/docs/reference/commands/fork-commands.md`.

`FORK_CONFIG.md` (in Polish) describes the tmux, Kitty and agent hook setup that goes
with the fork but lives outside this repository.
