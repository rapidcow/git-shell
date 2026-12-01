# gishd — a supervised, TUI-fronted git shell

Status: **design draft**, nothing implemented yet.
Supersedes (eventually): `rpi-4b/srv/git/bin/{sh,post-receive,shell-audit,init,setacl}`,
the `git-shell-commands/*acl` family, and `gish.c`.

---

## 0. TL;DR

One static binary, `gish`, with several personalities (multicall, like busybox):

| argv[0] / subcommand | runs as | what it is |
|---|---|---|
| `gish serve` | `git` (sshd `ForceCommand` / `command=`) | thin front end: authenticates the session, hands it to the daemon, relays the exit code |
| `gishd` | `git` (OpenRC `supervise-daemon`) | the supervisor: locks, spawns git, **audits by diffing refs**, rDNS cache, ACL decisions, owns `~git/my/self.git` |
| `gish keys %u %k %t %f` | `AuthorizedKeysCommandUser` | prints authorized_keys lines from the identity database |
| `gish hook <name>` | `git` (inside receive-pack) | policy hooks (`pre-receive`) that ask the daemon; never does audit |
| `gish tui [repo]` | `git`, super only, on a PTY | the terminal UI |
| `gish` (setuid, replaces `gish.c`) | caller → `git` | local admin entry point; same TUI/shell, attributed to the caller's GECOS |

The big idea: **the audit no longer happens in a hook.** The daemon snapshots refs,
runs `git-receive-pack` as *its own* child, snapshots refs again, and records the
difference. Nothing sshd does to the session (SIGHUP, TCP reset, client ^C) can stop
the daemon from writing the meta commit, and a crash is recovered from a journal.

---

## 1. Toolchain

Recommendation: **Rust**, one static `aarch64-unknown-linux-musl` binary.

| | Rust | Python 3 | Perl (status quo) |
|---|---|---|---|
| Pi build | cross: `cargo zigbuild --target aarch64-unknown-linux-musl` (~1 min on a laptop); native on the Pi 4 is ~10 min cold, fine incremental | none | none |
| Runtime deps | none (static); `git` | python3, py3-dnspython | perl, Net::DNS, IPC::Unix (custom), Encode::Locale, python3 *and* bash today |
| Rich TUI | `ratatui` + `crossterm`: real layout engine, popups, tables | stdlib `curses`: workable, but every widget is hand-rolled | `Curses::UI`: no |
| TTL-aware DNS | `hickory-resolver` (caches with real TTLs, negative caching via SOA) | dnspython (TTL exposed, cache by hand) | Net::DNS (TTL exposed, cache by hand) |
| fd passing / PTY / peercred | `nix` / `rustix`: first-class | `socket.send_fds`, `pty`: fine | painful |
| Startup cost on every `git fetch` | ~1 ms | ~60–100 ms on a Pi 4 | ~40 ms now |

Python would be a perfectly reasonable second choice (no compiling at all, and
`git-annex-shell` is already Python). What tips it to Rust is the TUI quality you
asked for, the static binary that drops five runtime deps from the APKBUILD, and
the fact that the front end sits in sshd's `ForceCommand` path where memory safety
and startup time both matter.

Crates (deliberately few): `tokio` (rt, net, process, signal, fs), `ratatui`,
`crossterm`, `hickory-resolver`, `serde` + `serde_json` + `toml`, `rustix`,
`ipnet`, `time`. No `git2`/`gix`: we **shell out to `git`** exactly like the Perl
does. git ≥ 2.46 is already a dependency, and it stays the source of truth for
object formats, ref backends, and hooks.

Budget: stripped binary under 6 MB, daemon RSS under 15 MB.

---

## 2. Process architecture

```
 ssh client ──TCP──▶ sshd ──(AuthorizedKeysCommand)──▶ gish keys ──┐
                      │                                             │ unix socket
                      │ ForceCommand / command=                     ▼
                      └──▶ gish serve ═══ fds 0,1,2 via SCM_RIGHTS ═▶ gishd ──spawn──▶ git-receive-pack
                             (waits for exit code)                 │   │                 │
                                                                   │   │   pre-receive ──┘ (gish hook → gishd: policy)
                                                                   │   ├─ per-repo lock table
                                                                   │   ├─ rDNS cache (TTL)
                                                                   │   ├─ journal  ~git/var/journal/
                                                                   │   └─ meta writer (store-meta, in-process)
                                                                   ▼
                                                           ~git/my/self.git  (identities, keys, ACL, config)
```

### 2.1 `gish serve` (front end)

1. Reads `SSH_CONNECTION`, `SSH_ORIGINAL_COMMAND` and the key fingerprint. The
   fingerprint is passed by the `command="gish serve --fp SHA256:…"` that
   `gish keys` emitted, so there is **no authorized_keys comment parsing** and no
   `SSH_USER_AUTH` dependency. `ExposeAuthInfo` stays as a cross-check.
2. Connects to `/run/gishd/sock` (0600 git:git). The daemon verifies
   `SO_PEERCRED` uid == git.
3. Sends `Session { fp, ssh_connection, command, tty: isatty(0) }` along with
   its stdin/stdout/stderr **as file descriptors** (SCM_RIGHTS).
4. Blocks reading one `Exit { code | signal }` message and exits with that code.

If sshd kills `gish serve`, nothing interesting dies with it. The git child belongs
to gishd, in its own process group and session; it sees EOF/EPIPE on the passed fds
and exits on its own terms, and gishd audits whatever actually happened.

Interactive (PTY) sessions are the one exception: TTY job control needs the shell
to be in sshd's session. So for `tty: true` the daemon replies `ExecLocal { argv }`
and the front end execs the TUI or shell itself. The TUI then reaches the daemon
over the same socket for every mutation (§7).

### 2.2 `gishd` (supervisor)

`tokio` single process, managed by OpenRC:

```sh
# /etc/init.d/gishd
supervisor=supervise-daemon
command=/usr/bin/gish
command_args="daemon"
command_user="git:git"
respawn_delay=1
respawn_max=0
```

Responsibilities:

* **Session dispatch**: resolve identity, apply the host ACL (§5), apply the repo ACL,
  take locks (§3), spawn git with a constructed environment (the same `REMOTE_*`,
  `SSH_CONNECTION_*` vars as today, so the existing `git-annex-shell` keeps working).
* **Audit** (§4).
* **rDNS** (§6).
* **Self repo**: the only writer of `~git/my/self.git`. It regenerates nothing:
  `gish keys` asks the daemon live.
* **Housekeeping**: `receive.autoGc=false` on managed repos; the daemon runs
  `git gc --auto` itself after the lock is released, so gc never holds or inherits a
  lock. This removes the close-on-exec special case in today's `lock_repo`.

**When gishd is down**, `gish serve` prints `server is restarting, try again` and
exits 75 (EX_TEMPFAIL); `supervise-daemon` brings it back within a second. Break-glass
is root on the Pi, as it is today.

---

## 3. Locking

Today: `flock` on `~git/lock/<escaped-path>.lock`, polled every 100 ms, writers only,
and anything run from `gish` bypasses it.

New:

* In-daemon per-repo lock table: `HashMap<RepoId, RwLock + FIFO wait queue>`.
  * `upload-pack`, `upload-archive`: **no lock** (git readers are already safe).
  * `receive-pack`, admin mutations, rollback, meta writes: exclusive, FIFO-fair.
* **The same flock file is still taken by the daemon** while it holds the exclusive
  lock, and it is inherited (not CLOEXEC) **only** by the `git-receive-pack` child.
  That gives two things:
  1. If gishd crashes mid-push, the orphaned receive-pack still holds the flock, and
     recovery (§4.3) blocks on it until the push really finishes.
  2. Shell users can opt in with `gish lock <repo> -- <cmd>`, which uses the same file.
* Waiting is visible. Instead of `waiting for another operation on this
  repository...`, the waiter sees, on stderr (sideband-safe because it happens before
  git starts):

  ```
  gish: pub/dotfiles.git is busy: receive-pack by ethan@RCs-T480s.tails.endfind.me (running 4s)
  gish: you are #2 in line; waiting up to 120s (^C to give up)
  ```
* Timeout stays at 120 s and is configurable in `self.git:config.toml`.

---

## 4. Auditing by state diff (the uninterruptible part)

### 4.1 Normal path

```
lock(repo)
journal.write(Pending { session, identity, peer, command, refs_before })   # fsync
child = spawn(git-receive-pack <repo>)        # own pgid; inherits flock fd
status = child.wait()
refs_after = for-each-ref + symbolic-ref HEAD
if refs_before != refs_after or status != 0:
    meta.commit(repo, delta(refs_before, refs_after), trailers, exit status)
journal.remove(session)                       # fsync dir
unlock(repo)
gc --auto (unlocked, low priority)
```

* `refs_before`/`refs_after` come from `git for-each-ref --format='%(objectname) %(refname)'`
  plus `HEAD`. This catches everything, including refs receive-pack's hooks wrote and
  partial updates from an aborted non-atomic push.
* The message format stays **byte-compatible** with today's `post-receive`
  (`updated:` / `created:` / `deleted:`, `(-a+b)` counts, shortstat, `Submitted-by:`,
  `From:`, `Host:`). Existing meta histories keep reading the same. New trailers:
  `Session:` (daemon session id), `Exit: 0` and, for nonzero exits, `Exit: 128 (client hung up)`.
* `refs/info/*` and `refs/swap/*` are excluded from the *report* exactly as now.
* The template's `post-receive` hook goes away. `pre-receive` stays as a policy-only
  hook (§5.4). If it dies, receive-pack rejects the push, which is the safe direction.

### 4.2 Admin commands

`setacl`, `describe`, `setbranch` and friends become daemon RPCs. Each one is a
journal entry followed by one meta commit with the same "I was invoked with the
following arguments" transcript format `shell-audit` uses now. `shell-audit` and its
`python3 -c` one-liner retire.

### 4.3 Crash recovery

On startup, for each `~git/var/journal/*.json`:

1. `flock` the repo's lock file (blocks while an orphaned receive-pack is still running).
2. Diff `refs_before` against the current refs.
3. Write a meta commit with the original attribution and `Recovered-by: gishd after restart`
   (`Exit: unknown`).
4. Remove the journal entry.

### 4.4 Drift detection (out-of-band changes)

The daemon keeps `refs_last_audited` per repo, read from the meta-ref's own
`packed-refs` snapshot so it survives restarts. Before every exclusive operation, and
at the end of every super-user shell session, it compares that against the live refs.
Any difference becomes a meta commit **before** the new operation:

```
out-of-band change detected

updated:
  refs/heads/master 1a2b3c4..5d6e7f8 (+2)
   3 files changed, 10 insertions(+)

Detected-by: gishd (pre receive-pack session 7f3c)
Last-shell-session: ethan@RCs-T480s, 2026-11-30T22:14Z..22:31Z
```

So a `git push` made from inside the super shell, a hand-edited ref, or a
`gish`-launched command still lands in the history. It can't be attributed precisely,
but it is never silent.

### 4.5 Keeping rollback targets alive (gc)

A meta commit's tree stores `packed-refs` as a *blob*, so the commits it names are
**not reachable** and `git gc` will eventually prune them. Rollback (§8) would then
fail. The fix is an anchor chain:

* `refs/info/anchor` points at a commit whose parents are
  `[previous anchor, every new tip introduced by this operation]` (an octopus with an
  empty tree; chunked if a push creates more than ~50 tips).
* One hidden ref, monotonic, keeps every tip ever audited reachable. It's cheap
  (commits only, no new trees) and filtered from snapshots like the rest of
  `refs/info`.
* It always lives **in the repo itself**, even when the meta-ref is externalized (§9),
  because the objects are there.

---

## 5. Identities, keys, and ACL

### 5.1 `~git/my/self.git`

A bare repo, administered **only** through gishd (its own `receive-pack` is refused
unless you are a global super; even then the daemon validates the tree before
accepting). Layout of `refs/heads/main`:

```
config.toml                 # daemon config: nameservers, lock timeout, canon-case names, defaults
hosts.toml                  # global host rules
identities/
  ethan.toml
  rc-laptop-ci.toml
repos.toml                  # per-repo ACL + per-repo settings (meta mode, etc.)
```

`identities/ethan.toml`:

```toml
id    = "ethan"                    # = REMOTE_USER; was the <...> part of the key comment
name  = "Ethan Meng"               # = REMOTE_NAME (GIT_AUTHOR_NAME for meta commits)
email = "ethan@rapidcow.org"
role  = "super"                    # "super" | "user"; GLOBAL, unrelated to per-repo `s`

[hosts]                            # evaluated before hosts.toml (§5.3)
allow = ["tails.endfind.me", "local", "100.64.0.0/10"]
deny  = ["ad.wisc.edu"]

[[key]]
fp      = "SHA256:Qm9vIGJvbyBib28..."
key     = "ssh-ed25519 AAAAC3Nza... RCs-T480s"
label   = "RCs-T480s"
added   = 2025-03-02T18:00:00Z
state   = "active"                 # active | disabled
hosts   = { allow = ["RCs-T480s.tails.endfind.me"] }   # optional per-key narrowing

[[key]]
fp      = "SHA256:b2xkIHBob25l..."
key     = "ssh-ed25519 AAAAC3Nza... Pixel-9-Pro"
label   = "Pixel-9-Pro"
state   = "disabled"
disabled = { at = 2026-10-01T00:00:00Z, reason = "phone wiped" }
```

`repos.toml`:

```toml
["pub/dotfiles.git"]
default = "r"                      # was: shell.permission
meta    = "internal"               # internal | external  (§9)
[ "pub/dotfiles.git".acl ]         # was: shell.<id>.permission
ethan        = "rwxs"
rc-laptop-ci = "r"
```

Every mutation is a commit on `main`, authored by the acting identity, with the same
trailers as meta commits. **`self.git`'s own history is the audit log for keys,
identities and ACLs.** Disabling a key is a commit; so is re-enabling one.

Live usage data (last-seen host and time per key) is not committed, since that
would mean a commit per fetch. It lives in `~git/var/seen.json`, which the daemon
rewrites at most once a minute.

### 5.2 `gish keys` (AuthorizedKeysCommand)

```
# sshd_config
AuthorizedKeysCommand     /usr/bin/gish keys %u %k %t %f
AuthorizedKeysCommandUser git
AuthorizedKeysFile        none
ExposeAuthInfo            yes
Match User git
    PermitTTY yes
    AllowTcpForwarding no
    X11Forwarding no
```

For an active key it prints exactly one line:

```
restrict,command="/usr/bin/gish serve --fp SHA256:Qm9v…" ssh-ed25519 AAAAC3Nza…
restrict,pty,command="/usr/bin/gish serve --fp SHA256:Qm9v…" ssh-ed25519 AAAAC3Nza…   # super keys
```

* Disabled keys print nothing, so sshd rejects them before any shell runs.
* Host rules that are pure CIDR are also emitted as `from="…"`, which makes sshd
  itself enforce them (defense in depth). Name-based rules are enforced by gishd,
  since sshd's `from=` uses unverified rDNS.
* If the daemon is unreachable, `gish keys` reads `self.git` directly
  (`git cat-file --batch`), so authentication degrades gracefully. Sessions still need
  the daemon.

Migration: `gish import-keys ~git/.ssh/authorized_keys` turns each
`Name <id>` comment into an identity and moves the keys over, and
`gish import-acl` sweeps every repo's `shell.*.permission` into `repos.toml`. During
the transition the daemon falls back to repo-config ACLs when `repos.toml` has no
entry.

### 5.3 Host-based, subdomain-sensitive ACL

Host patterns are matched against the **forward-confirmed** rDNS name (§6) on DNS
label boundaries:

| pattern | matches | does not match |
|---|---|---|
| `ad.wisc.edu` | `ad.wisc.edu`, `x.y.ad.wisc.edu` | `bad.wisc.edu`, `wisc.edu` |
| `local` | `RCs-T480s.local` | `localhost` |
| `=RPi-4B.local` | exactly that name | `x.RPi-4B.local` |
| `100.64.0.0/10` | any peer IP in the CIDR | — |
| `unresolved` | peers with no FCrDNS name | — |
| `*` | everything | — |

Evaluation:

1. Collect matching rules from: key-level → identity-level → global `hosts.toml`.
2. **The most specific match wins.** Specificity is the label count for names and the
   prefix length for CIDRs (an exact `=` name beats any suffix). The earlier level wins
   a tie, and within a level, `deny` beats `allow`.
3. No match at all → `hosts.toml` `default` (ship it as `deny`).

That way `allow = ["local"]` permits every mDNS host in one go and
`deny = ["ad.wisc.edu"]` bans a whole campus domain in one go, while
`allow = ["=my-lab-pc.ad.wisc.edu"]` can still punch one hole through the deny.

Case-insensitive. The `CANON_CASE` table moves to `config.toml` as display-only
data and never affects matching.

> Trust note: `.local` names come from your pinned tailnet resolvers, not mDNS
> multicast, so they are only as trustworthy as those resolvers. For anything
> security-critical, pair a name rule with the tailnet CIDR
> (`allow = ["100.64.0.0/10"]`), which sshd enforces via `from=`.

### 5.4 Repo permission letters

These are unchanged: `r w x a s`. Two fixes come along:

* **`a` (append-only) is enforced for receive-pack.** Today the `update` hook only
  guards `refs/info/*`, so an `a`-only identity can force-push. As far as I can tell,
  `a` only bites for git-annex via `GIT_ANNEX_SHELL_APPENDONLY`. The new `pre-receive`
  rejects non-fast-forward updates and deletions unless the identity has `w`.
* `refs/info/*` writes still require `s`. The meta-ref and anchor can't be pushed at all
  except by gishd.

Global `role = "super"` is separate from per-repo `s`. Only a global super gets a PTY,
the shell, the admin screens, key management and repo creation. Per-repo `s` keeps its
meaning: it may run `setacl`/`describe`/`setbranch` on *that* repo, and may now also
roll it back (§8).

---

## 6. rDNS with real TTLs

* `hickory-resolver` configured with the same pinned nameservers (from
  `config.toml`), `recurse` off, a 1 s timeout and 3 attempts.
* **Forward-confirmed reverse DNS**: PTR → name(s), then A/AAAA → address set. The
  name is accepted only if the peer address is *in* that set. The result is cached
  for `min(PTR TTL, A/AAAA TTL)`, clamped to [30 s, 1 day]. NXDOMAIN and failures are
  negatively cached using the SOA minimum, clamped to [10 s, 5 min].
* Lookups for a session start in parallel with key validation. Host ACL evaluation
  waits at most 1.5 s. Past that, the peer is treated as `unresolved` for ACL purposes
  and the audit trailer is patched in when the answer arrives (receive-pack is running
  meanwhile, so it's usually back in time).
* The TUI shows the cache (`:dns`) with remaining TTL per entry and lets you flush one
  entry or all of them.

> **Existing bug this replaces:** `bin/sh`'s `MY_gethostbyaddr` compares the
> forward record with
> `inet_aton($A->address) == $in_addr`. `==` is *numeric* comparison on packed
> binary strings: both sides numify to 0 for almost every address (silently, since
> `bin/sh` has no `use warnings`), so the forward-confirmation check
> **passes for any PTR answer**. Today that only affects log prettiness. Once host
> names drive ACLs it becomes a spoofing vector: anyone who controls the PTR for their
> own IP could claim `RCs-T480s.tails.endfind.me`. The fix is `eq`, or in Rust, set
> membership. It's worth patching in the Perl right now as a one-character fix. It also
> only checks the first A/AAAA record, which breaks multi-homed hosts.

---

## 7. The TUI

`ratatui` with no colour dependence: hierarchy comes from box drawing, reverse
video, bold/underline and dim, and everything stays readable with `TERM=vt100` or
`NO_COLOR`. Colour is an optional accent only.

### 7.1 Global keys (vi)

| keys | action |
|---|---|
| `j` `k` / `↓` `↑` | move |
| `gg` `G` | top / bottom |
| `^d` `^u` / `^f` `^b` | half / full page |
| `h` `l` / `Enter` | back / drill in |
| `H` `M` `L` | screen top / middle / bottom |
| `/` | **prefix search** (below) |
| `n` `N` | next / previous match |
| `Space` | toggle mark; `v` visual-line range mark; `V` clear marks |
| `:` | command line (completion on `Tab`) |
| `u` / `^r` | undo / redo a staged edit |
| `:w` | **commit staged edits** (opens a message editor; pre-filled summary) |
| `:q` `:q!` `ZZ` `ZQ` | leave screen (refuses with unsaved edits unless `!`) / write+quit / quit |
| `?` | context help (overlay lists every binding on this screen) |
| `!` | super shell (§7.6) |
| `^l` | redraw |
| `1`–`5` | jump to top-level tabs |

Edits on admin screens are **staged, like a vim buffer.** The title shows `[+]`,
and `:w` turns all staged edits into *one* `self.git` commit (or one meta commit for
repo-local changes). Leaving with unsaved changes asks the vim question. That makes
"what did I just change" reviewable before it exists, and produces one atomic audit
entry per intent.

### 7.2 Prefix search (no fuzzy)

* `/` opens a one-line prompt at the bottom. As you type, the list narrows to rows
  whose **search key starts with the typed text** (case-insensitive unless the query
  contains an uppercase letter, like vim's `smartcase`).
* The search key is the row's primary column: the repo path, identity id, key label
  or meta commit subject. The matched prefix is drawn **underlined**.
* Segment anchoring: a query containing `/` matches path segments
  positionally, so `pu/do` matches `pub/dotfiles.git`
  (each segment is a prefix of the corresponding segment). It's still strictly
  prefix logic, never subsequence matching.
* `Tab` extends the query to the **longest common prefix** of the remaining matches,
  like shell completion. With one match left, `Tab` completes it and `Enter` opens it.
* `Enter` keeps the filter and returns to normal mode (the filter shows in the status
  line as `/pub/do`). `Esc` clears it. `n`/`N` walk matches when the filter is set to
  highlight-only mode (`:set nofilter`).
* Implementation: the rows are kept sorted, so a prefix query is a binary search for the
  lower bound plus a scan while the prefix still matches. That's O(log n + k) and
  instant for thousands of repos.

### 7.3 Screens

**[1] Repos**

```
┌ gish ─ rpi-4b ─────────────────────────────────── ethan (super) ─ 3 sessions ┐
│ 1 Repos   2 Identities   3 Hosts   4 Sessions   5 Log                         │
├───────────────────────────────────────────────────────────────────────────────┤
│  PATH                        HEAD     LAST PUSH                 META    LOCK   │
│  pub/dotfiles.git            master   2h  ethan@RCs-T480s       int      ·     │
│▌ pub/gish.git                main     4m  ethan@RCs-MacBook-Pro ext   ◆ push  │
│  pub/notes.git               master   3d  rc-ci@cooper          int      ·     │
│  usr/ethan/backup.git        master   9d  ethan@RPi-4B          ext      ·     │
│  usr/ethan/photos.git  annex master  21d  ethan@Pixel-9-Pro     int      ·     │
│                                                                               │
├─ pub/gish.git ────────────────────────────────────────────────────────────────┤
│ Custom git-shell, ACL tools and repo meta-ref hooks                           │
│ ACL  ethan rwxs · rc-ci r · DEFAULT -        meta 418 commits (ext)            │
│ ◆ receive-pack by ethan from 100.83.157.49 (RCs-MacBook-Pro.tails…) 4s, 1 queued │
├───────────────────────────────────────────────────────────────────────────────┤
│ /pub/g█                                                     2/5  c:create ?:help│
└───────────────────────────────────────────────────────────────────────────────┘
```

Keys: `l`/`Enter` repo detail, `c` create, `a` ACL editor, `d` describe,
`b` set branch, `m` meta log, `!` shell with `cwd` set to the repo.

**Repo detail → Meta log (rollback)**

```
┌ pub/gish.git ─ meta: refs/info/rpi-self (external: ~git/my/self/pub/gish.git) ┐
│  #   WHEN              WHO                    SUBJECT                          │
│ 418  4m   ago          ethan@RCs-MacBook-Pro  Receive pack via ssh transport   │
│ 417  1d   ago          ethan@RCs-T480s        git shell: describe              │
│▌416  2d   ago          ethan@RCs-T480s        Receive pack via ssh transport   │
│ 415  2d   ago          gishd                  out-of-band change detected      │
│ 414  9d   ago          ethan@RPi-4B           ⟲ rollback to #409               │
├─ #416 ───────────────────────────────────────── diff vs CURRENT (would change) ┤
│  refs/heads/main        9a6b7fc → d3ed50f     (−1)                            │
│  refs/heads/tui         (absent) → 2ad60c3    (create)                        │
│  description            "Custom git-shell…" → (same)                          │
│  HEAD                   refs/heads/main → (same)                              │
├───────────────────────────────────────────────────────────────────────────────┤
│ R:rollback to #416   Tab:toggle message/diff   y:yank hash   /:prefix   ?:help │
└───────────────────────────────────────────────────────────────────────────────┘
```

**Repo create** (`c`): a form, `j`/`k` between fields, `i`/`Enter` to edit a field,
`Tab` completes paths

```
┌ create repository ────────────────────────────────────────────────────────────┐
│  Path            pub/new-thing.git█           (pub/ = ~ , usr/<u>/ = ~<u>)      │
│  Description     A thing that is new           (required; :set blank to skip)  │
│  Default branch  master                        [master] main  other…          │
│  Object format   sha1                          [sha1] sha256                   │
│  Meta-ref        external → ~git/my/self/pub/new-thing.git   [ext] int  none   │
│  Template        /srv/git/template                                            │
│  ACL             ethan rwxs   (you)                                           │
│                  DEFAULT -                         + add identity…            │
├─ will run ────────────────────────────────────────────────────────────────────┤
│  git init --bare --template=/srv/git/template pub/new-thing.git               │
│  write description; repos.toml += [pub/new-thing.git]; init meta + anchor     │
├───────────────────────────────────────────────────────────────────────────────┤
│ ZZ:create   ZQ:cancel                                                         │
└───────────────────────────────────────────────────────────────────────────────┘
```

No more `~/bin/init` parameters to remember. The defaults come from
`config.toml [create]`, and the form *is* the documentation.

**[2] Identities**: the identity-centric view you asked for

```
┌ Identities ──────────────────────────────────────────────────────────────────┐
│  ID            ROLE   KEYS  LAST SEEN                       REPOS (r/w/s)     │
│▌ ethan         super  5/6   4m   RCs-MacBook-Pro.tails…     41 / 38 / 36      │
│  rc-ci         user   1/1   3d   cooper.tails.endfind.me     3 /  0 /  0      │
│  laptop-old    user   0/2   211d ad-xyz.ad.wisc.edu   ⚠      2 /  2 /  0      │
├─ ethan ─ keys ───────────────────────────────────────────────────────────────┤
│  [ ] RCs-T480s       ed25519  SHA256:Qm9v…  active    2h   RCs-T480s.tails…   │
│  [x] RCs-T480        ed25519  SHA256:Zm9v…  active  402d   ad-12.ad.wisc.edu ⚠│
│  [x] Pixel-9-Pro     ed25519  SHA256:b2xk…  disabled  61d  —                  │
│  [ ] RCs-iPad        ecdsa    SHA256:aXBh…  active    9d   RCs-iPad.local     │
├─ host rules ─────────────────────────────────────────────────────────────────┤
│  allow tails.endfind.me · allow local · allow 100.64.0.0/10 · deny ad.wisc.edu│
├──────────────────────────────────────────────────────────────────── [+] ─────┤
│ Space:mark  D:disable marked  E:enable  X:delete  A:add key  e:edit rules  :w │
└──────────────────────────────────────────────────────────────────────────────┘
```

* `⚠` marks a key whose last-seen host **would be denied by the current rules**. That's
  the "which machines still have access when I can't prove they should" view.
  `:filter stale 180d` narrows to keys unused for 180 days.
* `A` (add key) takes a pasted `ssh-ed25519 …` line, or `@url` to fetch one, shows the
  fingerprint and asks for a label. It's staged until `:w`.
* `:new-identity` is a small form: id, name, email, role, initial rules.

**[3] Hosts**: global `hosts.toml` rules, plus a live "who would be allowed"
evaluator. Type a name or IP and see which rule wins at each level and why.

**[4] Sessions**: live daemon sessions and the lock queue. `K` asks the daemon to
terminate a session; the audit still runs.

**[5] Log**: tail of the daemon log and the `self.git` history, prefix-searchable.

### 7.4 Command line (`:`)

`:create`, `:acl <id> <perm>`, `:describe …`, `:branch …`, `:rollback #416`,
`:disable <fp|label>`, `:dns [flush [name]]`, `:set [no]filter`, `:shell`, `:w`,
`:q`. `Tab` completes command names, repo paths (by prefix, naturally), identity ids
and key labels.

### 7.5 Non-super users

They get no TUI. Their ssh command surface is today's one (`getacl`, `listacl`,
`setacl`, `describe`, `setbranch`, `whoami`, `myip`, `locale`, git transports, annex),
now served by the daemon. A no-command login shows the same "Hello, you've
successfully authenticated" message.

### 7.6 The super shell

* `ssh -t git@rpi-4b` as a global super opens the TUI. `!` or `:shell` drops into
  `/bin/ash` on the same PTY, and exiting the shell returns to the TUI.
  `ssh -t git@rpi-4b shell` goes straight to the shell.
* The environment is `gish.c`'s cleaned environment plus `GIT_AUTHOR_NAME/EMAIL` and
  `GIT_COMMITTER_*` from the identity, `PATH` with `gish` first, and `GISH_SESSION`.
* Inside the shell, run `gish` (no args) in any directory:
  * if the cwd is inside a git dir, the TUI opens **directly on that repo's meta log**;
  * otherwise it opens the repo list, pre-filtered to the cwd as a prefix.
* A one-line prompt hint (`PS1` via `ENV=`) shows `[repo: pub/gish.git]` when the cwd
  is a git dir.
* When the shell exits, the daemon runs drift detection (§4.4) over every repo touched
  during the session. "Touched" means a ref mtime newer than the session start, which
  is cheap.
* Optional: `config.toml [shell] record = true` records the PTY stream (the TUI is
  already a PTY proxy) as an asciicast under `~git/var/sessions/`, with a pointer
  trailer in any drift commit.

The local setuid `gish` (today's `gish.c`) becomes the same binary. It does a uid check
plus a group check, drops to git, and attributes the session to the caller's GECOS,
as it does now.

---

## 8. Rollback

The meta-ref stays monotonic. Rollback is an operation that *appends*.

1. Pick meta commit `#N` in the TUI (or `:rollback <hash>`).
2. The daemon parses `#N`'s tree: `packed-refs`, `HEAD`, `description`, `config`
   (`pre-update` already runs `pack-refs --all`, so `packed-refs` is complete).
3. It computes the plan against current refs and shows it, as in the mockup above.
   Options: `refs only` (default) / `refs + HEAD` / `refs + HEAD + description` /
   `everything` (config included; ACL keys inside config are skipped, since ACL lives
   in `self.git`).
4. Confirm by typing the target number (`416`), not just `y`.
5. Under the exclusive lock: drift check, then a `git update-ref --stdin`
   **transaction with old-value checks**, so it's atomic and refuses to run if
   anything moved.
6. Meta commit: `⟲ rollback to #416 (<hash>)`, with the full delta in the standard
   format and a trailer `Rollback-to: <hash>`.
7. Missing objects are reported per ref before anything is applied. With the anchor
   chain (§4.5) this only happens for history that predates gishd.

Rolling back a rollback is just another rollback.

---

## 9. Externalized (hidden) meta-refs

Per repo, `repos.toml` `meta = "internal" | "external" | "none"`:

* **internal**: today's behaviour, `refs/info/rpi-self` inside the repo. The repo also
  gets `uploadpack.hideRefs = refs/info` and `receive.hideRefs = refs/info`, so clients
  don't even see it advertised.
* **external**: meta commits and their snapshot blobs/trees live in
  `~git/my/self/<repo-path>.git` (bare, created on demand), ref `refs/meta/main`.
  `store-meta` already supports this split. Its `top` (what to snapshot) and `repo`
  (where objects go) arguments differ, and the daemon's port keeps that. The
  snapshotted repo carries nothing but `refs/info/anchor`.
* `:meta externalize` and `:meta internalize` move the history (`git fetch` of the meta
  ref between the two object stores, then delete the old ref), with a meta commit
  recording the move.

`self.git` itself is meta-tracked in its own history (its commits *are* the audit
log), so it doesn't need a separate meta-ref.

---

## 10. On-disk layout (git's HOME = /var/db/git)

```
/var/db/git/
  pub/ usr/...                 repos (unchanged)
  my/self.git                  identities, keys, ACL, config        (§5.1)
  my/self/<path>.git           externalized meta stores             (§9)
  var/journal/                 pending audit entries                 (§4.3)
  var/seen.json                last-seen per key
  var/sessions/                optional PTY recordings
  lock/                        flock files (same as today)
/run/gishd/sock                daemon socket
/var/log/git/gishd.log         log (same line format as shell.log, plus session id)
```

---

## 11. Phases

Each phase leaves a working system and is cut over by changing one line in
`sshd_config` (or `authorized_keys`), so rolling back means changing that line back.

| # | Deliverable | Replaces |
|---|---|---|
| 1 | `gishd` + `gish serve`: dispatch, daemon-side locking, audit-by-diff, journal and recovery, TTL rDNS with fixed FCrDNS, anchor chain. Still reads today's `authorized_keys` comments and repo-config ACLs; still writes `refs/info/rpi-self` through the existing `store-meta`. | `bin/sh`, `post-receive`, `shell-audit`, lock code |
| 2 | `self.git`, `gish keys`, importers, identity/host ACL, `pre-receive` with `a` enforcement, native Rust `store-meta` port (byte-identical output, verified against the Perl on a corpus of real repos) | `authorized_keys` parsing, `*acl` commands, `update` hook, perl deps |
| 3 | TUI, read-only: tabs, prefix search, meta log with diffs, identities/keys with last-seen and ⚠ | — |
| 4 | TUI mutations: staged edits + `:w`, create-repo form, key add/disable/delete, ACL editor, describe/branch, rollback | `bin/init`, `bin/setacl` |
| 5 | Super shell + `gish` in-repo launch, drift detection, session recording, external meta + move, setuid `gish` | `gish.c` |

After phase 2, the APKBUILD `depends` shrinks to `git openssh-server` (plus
`python3` only while `git-annex-shell` stays Python).

---

## 12. Open questions

1. **Rust OK?** (Python is the fallback; the design doesn't change, only §1.)
2. `self.git` is daemon-write-only. Should a global super still be allowed to
   `git push` to it from a laptop (validated by the daemon in `pre-receive`)? That's
   handy for bulk edits in `$EDITOR`.
3. Should `seen.json` (last-seen per key) be committed to `self.git` periodically
   (say, daily) for history, or stay purely ephemeral?
4. Should per-repo `s` holders get rollback, or only global supers?
5. Default for new repos: external or internal meta?
