# devspace

Scaffolding for running the Retell backend and dashboard locally: one command
sets up a workspace with both repositories, and one command runs both dev
servers behind a terminal dashboard.

## Install

```sh
cargo install --path .
```

This installs a single `ds` binary. It requires macOS or Linux, Git, NVM, and
`bash`.

## Command guide

Run `ds help` (or just `ds`) for a guide to every command, worker
aliases, setup requirements, and terminal controls. `ds start --help` and
`ds stop --help` show the argument reference.

## Initialize a workspace

Configure Git authentication with access to the private RetellAI repositories,
and install NVM and the Node version in each repository's `.nvmrc`. Then, in a
new **empty** directory:

```sh
mkdir retell && cd retell
ds init
```

`init` sets up both repositories in parallel. For each one, it makes a shallow
clone with `git clone --depth 20` (the latest 20 commits of the default branch),
then runs `nvm use` and `npm ci` in the checkout. Output lines are labeled
`backend |` or `frontend |`. It then writes a guide for coding agents and creates
`.devspace_uds/` for local process communication:

```text
retell/
  retell-dashboard-v2/
  retell-backend/
  CLAUDE.md
  AGENTS.md
  .devspace_uds/
```

`CLAUDE.md` and `AGENTS.md` have the same content, from
`assets/workspace_agents.md` in this repository.

`init` refuses to run in a directory that is not empty. If either repository
fails (for example, when a clone is denied or its Node version is not installed)
or you press Ctrl+C, it stops the other one and removes what it created, so it
can be rerun in the same directory. Git cannot prompt for credentials during
`init`; a clone that needs them fails instead.

Every other command finds the workspace by looking for `.devspace_uds/` in the
current directory and its parents, so they also work from inside a checkout.

## Start the development servers

With the Node version in each repository's `.nvmrc` installed (run `nvm install`
in a checkout after its `.nvmrc` changes), run:

```sh
ds start
```

Run this inside your AWS vault environment. The command requires at least one
environment variable whose name contains `AWS`.

In an interactive terminal, a full-screen dashboard shows a purple backend pane
and a blue frontend pane, split into equal left/right halves. New stdout/stderr
appears at the bottom of its worker's pane; older wrapped lines scroll off the
top. Stderr is highlighted in red. Worker status, supervisor PIDs, and elapsed
time stay visible, and the panes resize with the terminal.

Every restart shows both panes, including a single-worker restart. The prompt
and cursor are restored on exit or Ctrl+C, with a compact status summary.
Failure summaries retain the latest diagnostic lines. Output redirected to a
file or pipe remains plain stdout/stderr rather than terminal animation.

With no arguments, `start` starts every missing worker and reattaches to workers
that are already running, replaying their history before continuing live output.
Running it again preserves existing workers and their PIDs.

`start` acts as a coordinator. Each new worker gets a detached supervisor (the
same binary, in its own session) that runs these commands from its checkout;
workers start concurrently:

```sh
nvm use
npm ci  # only when dependency installation is needed
npm run dev
```

NVM is loaded from `$NVM_DIR/nvm.sh` (default: `~/.nvm/nvm.sh`). Each step must
succeed before the next runs. The supervisors forward server stdout and stderr
to the coordinator over Unix domain sockets. The coordinator displays the output
while waiting for readiness and shows each supervisor's PID. Once both servers
are ready, it stays attached and continues streaming output until you press
Ctrl+C. Both supervisors and their servers remain running after you detach the
coordinator.

Readiness uses `Listening on <port>` for the backend and `Ready in ...`
for Next.js. The UI treats these log messages as readiness signals. Next.js will
still compile individual pages on demand. There is no startup time limit: the
coordinator waits for both readiness signals for as long as the servers keep
running. If startup fails, the coordinator stops the processes it launched.
Pressing Ctrl+C exits only the coordinator and leaves the workers and their
Node/npm processes running, even while waiting for readiness.
Run `ds start` again to reattach and start any missing workers. Pass
worker arguments to restart specific workers instead.

A worker whose server exits, or prints nodemon's `app crashed` banner, shuts
itself down and reports the failure.

After the coordinator exits, supervisors continue capturing all stdout/stderr in
temporary disk-backed journals for their current lifetime. Restarting a worker
starts a fresh journal; stopping it removes its journal. Output is not truncated
to the dashboard's visible scrollback limit, but a journal that passes 5 GiB is
emptied and starts over, so reattaching replays only the output since then. Use
`ds stop` to stop both supervisors and their servers.

### Log files

Each supervisor also writes its server's raw stdout/stderr to a plain-text log
in the workspace root, named after the checkout:

```text
retell-backend.log
retell-dashboard-v2.log
```

Output is appended as it arrives, whether or not a coordinator is attached, so
`tail -f retell-backend.log` follows the server live. Starting or restarting a
worker truncates its log; stopping a worker leaves the log in place. A log that
passes 5 GiB is emptied and starts over, discarding the earlier output.

### Dependency installation

Dependency installation is cached separately for each checkout. `init` runs
`npm ci` once and records the successful installation. Starts skip it when
`node_modules` and its success marker exist and the package files, lockfiles,
project/user `.npmrc`, Node/npm versions, and npm environment settings match.
Changes to npm's installed lockfile also trigger a fresh installation. Ordinary
application source edits do not trigger installation. Failed or interrupted
installs are retried on the next start.

To force a clean install, delete `.chat-escalation-install.json` inside the
relevant checkout's `node_modules`, then run `ds start` again.

## View logs without starting servers

```sh
ds start none
```

This replays stdout/stderr history and streams live output from existing
workers. It never starts or restarts a worker. Both panes remain visible;
stopped workers show `Not running`. If neither worker is running, the dashboard
stays open until Ctrl+C. This mode does not require AWS credentials, NVM, or
repository checkouts. Use `none` alone; it cannot be combined with worker
targets.

## Restart selected workers

Pass one or more worker arguments to `start` inside your AWS vault environment:

```sh
ds start be        # or backend
ds start fe        # or frontend
ds start all
ds start be fe     # multiple targets are supported
```

Explicit targets request a restart. The coordinator sends each selected running
worker a `stop` message. Each worker kills its Node/npm process group, replies
with an `exited` message, and exits itself. A selected worker that is already
stopped is simply started. Repeated aliases are deduplicated. After receiving
every selected worker's exit acknowledgment, the coordinator waits one second
and launches their replacements through the same startup flow as `ds start`.

Unselected workers keep running. The coordinator sends them `reattach`, replays
their journaled stdout/stderr history in order, and resumes live streaming into
their panes. For example, `start be` replaces only the backend, but shows both
the new backend output and the existing frontend's history and live output. The
coordinator stays attached after the selected replacement servers are ready.
Press Ctrl+C to detach it while leaving all workers running.

Required checkouts and NVM are validated before stopping existing workers. If a
worker does not acknowledge shutdown within 15 seconds, the command fails
without launching replacements. A failed replacement startup stops only
replacements launched by that command. Ctrl+C exits the restart coordinator
without killing running workers or replacements. Any stop requests already sent
still complete; an interrupted restart does not launch replacements that have
not yet been started.

## Stop development servers

```sh
ds stop            # all workers (default)
ds stop be         # or backend
ds stop fe         # or frontend
ds stop all
ds stop be fe      # multiple targets; repeated aliases are deduplicated
```

This sends a shutdown request to the selected running workers in this workspace.
Unselected workers keep running. Each worker terminates its Node/npm process
group, sends an `exited` acknowledgment, and exits. The command waits for the
acknowledgments and for the worker endpoint locks to be released, then exits
without launching replacements. Running it when no selected workers are running
succeeds.

Stopping does not require an AWS vault environment or NVM. If a `start`
coordinator is still attached, exit it with Ctrl+C before running `stop`.

## Squash a branch in a temporary copy

```sh
ds squash retell-backend
ds squash retell-dashboard-v2
```

`ds squash` copies the checkout, including `.git` and untracked files, to a
private temporary directory. It skips `node_modules` at every level. Only the
directory path goes to stdout, so you can enter the copy directly.

```sh
cd "$(ds squash retell-backend)"
```

Every Git command runs in the copy with hooks disabled. The original checkout
stays untouched. Using the last fetched `origin/HEAD`, `ds` finds the merge base
of the current branch and the default branch, then removes all remotes from
the copy. This requires no network access. If the branch has no commits of its
own, the command fails and removes the copy.

`ds` squashes the branch commits into one commit, then runs a mixed reset to
the merge base. The working files keep the branch changes and any local edits.
Nothing is staged, and newly added files appear as untracked. Immediately
afterward, `git show ORIG_HEAD` shows the squash commit without the local edits.

### Squash a GitHub pull request

```sh
cd "$(ds squash https://github.com/RetellAI/retell-backend/pull/5367/)"
```

This works from any directory. It requires an authenticated GitHub CLI (`gh`)
and Git HTTPS access to the repository. Paths, queries and fragments after the
PR number are ignored. In a fresh temporary repository, `ds` fetches the PR
head and target branch directly by URL without adding a remote. It performs
the same squash and mixed reset using their merge base. In this example,
`pr-5367` points to the merge base and the PR changes are unstaged.

Run `ds clean` to delete all local and pull request copies created by
`ds squash` in the current system temporary directory. This permanently removes
any edits inside those copies without prompting. Finish any running squashes
and leave the copies before cleaning.

## Internal process communication

Every endpoint owns a Unix datagram socket in the workspace's `.devspace_uds/`
and can send JSON messages to, and receive them from, any other endpoint:

```text
.devspace_uds/
  coordinator.sock
  backend.sock
  frontend.sock
```

Messages carry a `source` and a `type`; the full set is the `Message` enum in
`src/uds.rs`. Supervisors send `output` messages with `stream` (`stdout` or
`stderr`) and `text`, then a distinct `ready` message with supervisor and child
PIDs. `spawned` and `error` messages provide startup and failure information.
Log chunks are bounded to fit macOS Unix datagram limits, and active receivers
apply backpressure.

Restart and stop use a `stop` request and matching `exited` reply, correlated by
a unique `request_id`. `start` and `stop` share the coordinator endpoint, so
only one coordinator runs at a time.

Reattachment uses `reattach` and a matching `reattached` completion message.
Replayed and subsequent live `output` messages include an `attachment_id` and
monotonic `sequence`. This excludes stale in-flight messages from earlier
coordinators and preserves the handoff without gaps or duplicate output. Replay
is serialized with the live output readers; a slow replay applies pipe
backpressure rather than dropping output.

Per-endpoint `.lock` files prevent concurrent owners and allow stale sockets to
be reclaimed after a crash. These files remain after exit; sockets are removed
on normal shutdown.

## Source layout

```text
src/
  main.rs            command-line definition and dispatch
  commands/          help, init, squash, start, stop
  coordinator.rs     start/restart/attach/stop orchestration
  supervisor.rs      detached per-worker supervisor (hidden subcommand)
  nvm.rs             shell with a checkout's Node version and dependencies ready
  dependencies.rs    cached `npm ci` (hidden subcommand)
  output_history.rs  output journal, log file, and replay
  uds.rs             message types and the socket mailbox
  ui/                dashboard, log panes, and inline panels
assets/
  workspace_agents.md  content of the generated CLAUDE.md / AGENTS.md
```
