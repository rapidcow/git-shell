# nw-gish — new git shell, daemon, and `fancy`

Status: **design draft, revision 3** (phase 1 SSH path implemented; HTTP mTLS added for `git.rapidcow.org`). Rust.

It replaces, eventually, `rpi-4b/srv/git/bin/{sh,post-receive,shell-audit,init,setacl}`
and the `git-shell-commands/*acl` family. `gish.c` (the setuid launcher) stays: it
already puts `/srv/git/bin` on `PATH`, which is all it needs to do.

First production target is the internet-facing host **`git.rapidcow.org`**, where
HTTPS mTLS (`nginx` + `git-http-backend`) is needed alongside SSH. Hosts like
`rpi-4b` remain SSH-only and differ strictly through `/etc/nw-gish/config.toml`
(hostname, `[meta] ref`, `[http]` disabled, etc.).

---

## 0. TL;DR

The commands are separate programs, built from a Cargo workspace of small library
crates. They're installed into **`/srv/git/bin`**, which is the git user's `PATH`
(`~git/bin` → `/srv/git/bin`), and **not** into `/usr/bin`. Log in as git (via `gish`)
and you have all of them; nobody else does.

| command | runs as | role |
|---|---|---|
| `nw-gish` | git, sshd `command=` | **the `~git/bin/sh` replacement.** Identifies the session, hands its fds to the daemon, relays the exit code. Super + PTY → execs `fancy` or a shell. |
| `nw-gishd` | git, OpenRC `supervise-daemon` | the supervisor: locks, spawns git, **audits by diffing refs**, rDNS cache, ACL decisions, meta writer |
| `nw-gish-keys` | git, sshd `AuthorizedKeysCommand` | prints authorized_keys lines from `~git/my/self.git` |
| `nw-gish-hook` | git, inside receive-pack | `pre-receive` policy (append-only, `refs/info` guard); asks the daemon |
| `nw-gishctl` | git | plain CLI for scripting: `status`, `sessions`, `lock <repo> -- cmd`, `dns [flush]`, `recover`, `import-keys`, `import-acl`, `import-meta` |
| `fancy` | git, super only, on a PTY | the TUI. The **cwd decides the mode** (§7.1). `fancy <screen>` and `fancy-<screen>` (symlink) open one screen directly. |

`fancy`'s screens are separate modules, each exposed as its own command:

```
fancy            # mode from cwd: inside a repo → that repo; elsewhere → global
fancy-repos      # global repo list            (= fancy repos)
fancy-new        # create-repository form      (= fancy new [path])
fancy-meta       # meta history + rollback     (= fancy meta [repo])
fancy-acl        # ACL editor                  (= fancy acl [repo])
fancy-ids        # identities & keys           (= fancy ids [id])
fancy-hosts      # host rules + evaluator      (= fancy hosts)
fancy-sessions   # live sessions, lock queue   (= fancy sessions)
fancy-audit      # cross-repo timeline from info.git, drift scan
```

They're one binary for size reasons, but they behave like separate commands. Each
screen can still *jump* to another one in-process (`gi` from a repo row opens
`fancy-ids` filtered to that repo's identities, and so on), and `:q` returns to where
you came from.

The core idea is unchanged: **the audit no longer happens in a hook.** The daemon
snapshots refs, runs `git-receive-pack` as *its own* child, snapshots again, and
records the difference. sshd can't interrupt it, and a journal survives a crash.

---

## 1. Workspace layout and toolchain

```
nw-gish/
  Cargo.toml                    # [workspace]
  crates/
    core/      gish-core        config, paths, repo discovery + path checks, git subprocess helpers,
                                ref snapshots, identity + ACL evaluation
    proto/     gish-proto       daemon socket protocol (serde types, length-prefixed frames, SCM_RIGHTS)
    meta/      gish-meta        store-meta port (snapshot trees), meta commit writer, delta formatting
    dns/       gish-dns         forward-confirmed rDNS with a TTL cache
    stage/     gish-stage       grafted staging git dirs (§7.3)
    ui/        fancy-ui         widgets: prefix-search list, form, diff pane, status/command line, keymap
  bin/
    nw-gish/   nw-gishd/   nw-gish-keys/   nw-gish-hook/   nw-gishctl/   fancy/
  dist/
    APKBUILD   nw-gishd.initd   nw-gishd.confd   config.toml   *.pre-install ...
```

The dependencies are split along those lines. `nw-gish` links only `core` and `proto`:
no tokio, no ratatui, no DNS. It sits in sshd's path on every fetch, so it stays tiny
and starts in about 1 ms. Only `nw-gishd` links tokio and hickory, and only `fancy`
links ratatui/crossterm.

Crates used: `tokio`, `hickory-resolver`, `ratatui`, `crossterm`, `serde`,
`serde_json`, `toml`, `rustix`, `ipnet`, `time`. No git library. We shell out to
`git` (≥ 2.46), as the Perl does.

**Building on Alpine:** this follows the aports convention. `makedepends="cargo"`,
`prepare()` runs `cargo fetch --locked`, `build()` runs
`cargo build --frozen --release`, and `package()` installs into
`$pkgdir/srv/git/bin`, then symlinks `fancy-*` → `fancy`. Cross-building from a
laptop is `cargo zigbuild --release --target aarch64-unknown-linux-musl`, then you
copy `target/…/release/` over.

---

## 2. Configuration

Nothing site-specific is compiled in. The only built-in path is the config file's
location: `/etc/nw-gish/config.toml`, overridable with `NW_GISH_CONFIG` or `--config`.
That file is root-owned and shipped as an apk config file, so upgrades leave your
edits alone (`.apk-new`). It's root-owned so that the git user, and so a super's
shell, can't quietly widen the policy that governs it.

```toml
[server]
hostname = "git.rapidcow.org"       # shown in clone URLs, motd, fancy's title bar
aliases  = ["rpi-4b.local"]         # also accepted / displayed
home     = "/var/db/git"            # git's $HOME, repo root
libexec  = "/srv/git"               # template/

[meta]
ref    = "refs/info/rdk-self"       # in-repo mirror ref (§9): rdk-self on git.rapidcow.org, rpi-self on rpi-4b
store  = "my/self/info.git"         # central record of ALL repos' meta (relative to home)
mirror = true                       # default for new repos: also keep `ref` in the repo

[admin]
repo = "my/self.git"                # identities, keys, ACL, host rules (§5)

[http]
enabled         = true                          # enable mTLS Smart HTTP listener (git.rapidcow.org)
socket          = "/run/nw-gishd/http.sock"     # separate from daemon.socket; 0660 git:nginx
group           = "nginx"
crl             = "/etc/nw-gish/client-crl.pem" # optional Root + PiPi CRL checked on disk
identity_field  = "san_email"                   # SAN email:<identity>
committer_name  = "HTTP Git"                    # configurable meta committer for HTTP pushes
committer_email = "www@rdk.rapidcow.org"        # e.g. www@<nodename>.<domain>

[dns]
nameservers = ["100.83.157.49", "100.115.212.41", "100.76.12.54", "100.100.100.100"]
timeout_ms  = 1000
attempts    = 3
canon_case  = ["RCs-T480s", "RCs-MacBook-Pro", "RPi-4B", "Pixel-9-Pro", "cooper"]  # display only
canon_zones = ["tails.endfind.me", "local"]

[lock]
timeout = 120

[create]
default_branch = "master"
object_format  = "sha1"
template       = "/srv/git/template"

[log]
path = "/var/log/git/nw-gishd.log"
```

### OpenRC

`/etc/init.d/nw-gishd`:

```sh
#!/sbin/openrc-run

name="nw-gishd"
description="new git shell daemon"

supervisor=supervise-daemon
command="/srv/git/bin/nw-gishd"
command_args="${NW_GISHD_OPTS}"
command_user="git:git"
respawn_delay=1
respawn_max=0
output_log="/var/log/git/nw-gishd.out"
error_log="/var/log/git/nw-gishd.err"

depend() {
	need localmount
	after net firewall tailscale
	use dns logger
}

start_pre() {
	checkpath -d -m 0750 -o git:git /run/nw-gishd
	checkpath -d -m 0750 -o git:git /var/db/git/var /var/db/git/var/journal /var/db/git/var/stage
	checkpath -d -m 0750 -o git:git /var/log/git
}
```

`/etc/conf.d/nw-gishd`: `NW_GISHD_OPTS=""` (for example `--config …` or `-v`).
`rc-service nw-gishd reload` sends SIGHUP, which re-reads `config.toml` and flushes
the DNS cache.

---

## 3. Process architecture

```
 ssh ──▶ sshd ──AuthorizedKeysCommand──▶ nw-gish-keys ─┐
          │                                             │  /run/nw-gishd/sock (0600 git:git)
          └─ command= ──▶ nw-gish ══ fds 0,1,2 (SCM_RIGHTS) ═▶ nw-gishd ──spawn──▶ git-receive-pack
                                                               │   │                 └ pre-receive: nw-gish-hook ─▶ nw-gishd
 https ──▶ nginx (mTLS: Root+PiPi CA, CRL)                     │   └────spawn──▶ git-http-backend
             └─ X-SSL-Client-Cert ──▶ /run/nw-gishd/http.sock ─┤
                                        (0660 git:nginx)       ├ lock table + flock files
                                                               ├ rDNS cache (TTL)
                                                               ├ journal   ~git/var/journal/
                                                               └ meta writer ─▶ ~git/my/self/info.git (+ in-repo mirror)
 local: gish (setuid C) ─▶ ash as git ─▶ fancy / nw-gishctl ──RPC──▶ nw-gishd
```

### 3.1 `nw-gish`

1. The key fingerprint arrives via `command="/srv/git/bin/nw-gish --fp SHA256:…"`
   (emitted by `nw-gish-keys`), so there's no authorized_keys comment parsing.
   `SSH_USER_AUTH` is kept as a cross-check.
2. It parses `SSH_CONNECTION`. It keeps the localhost `SSH_CONNECTION='…'` proxy
   override that `ANON_sh` relies on.
3. Non-PTY: it connects to the socket (the daemon checks `SO_PEERCRED` uid = git),
   sends `Session{fp, ssh_connection, command}` plus fds 0/1/2, and waits for
   `Exit{code|signal}`.
4. PTY and global super: it asks the daemon for a session token, then **execs** `fancy`
   (no command) or `/bin/ash` (`ssh -t git@host shell`) in sshd's own session, so job
   control works. `fancy` and the shell reach the daemon over the socket for every
   mutation.
5. Daemon down: it prints `nw-gish: server restarting, try again` and exits 75.

### 3.2 Local git user = super

A process running as uid git with no ssh session (`gish`, `su git`, cron) is treated
as a **global super**. Its identity is `GIT_AUTHOR_NAME` (set by `gish` from the
caller's GECOS) plus `USER@hostname`. That grants no new power: uid git can already
write every repo. It just means `fancy`, `nw-gishctl` and friends all work from a
`gish` shell, with attribution.

### 3.3 `nw-gishd`

* **Dispatch:** identity lookup → host ACL (§5.3) → repo ACL → lock (§4) → spawn git
  in its own session/pgid, with today's environment variables (`REMOTE_USER`,
  `REMOTE_NAME`, `REMOTE_IDENT`, `REMOTE_USER_PERMISSION`, `SSH_CONNECTION_*`), so
  `git-annex-shell` and the `/srv/git/cmd` scripts keep working unchanged.
* **Audit** (§6), **rDNS** (§8), **meta store** (§9).
* **gc:** managed repos get `receive.autoGc=false`. The daemon runs `git gc --auto`
  after releasing the lock, which removes today's close-on-exec dance.

### 3.4 HTTP mTLS (`nginx` + `git-http-backend`, `git.rapidcow.org`)

For environments where SSH is blocked or too risky—particularly when sharing
repositories with untrusted external parties—`nw-gishd` exposes **stateless
Smart HTTP push/pull only** (`git-upload-pack` and `git-receive-pack`). No admin
commands (`cmd/`), `git-annex-shell`, or PTY/`fancy` access exist over HTTP.

1. **PKI & Trust Chain (`homenet-pki`):**
   * The server's own HTTPS certificate (`ssl_certificate`) remains a standard
     public cert so `git` clients trust the server without custom root installs.
   * Client authentication uses a **custom private CA bundle** (`ssl_client_certificate`,
     **never** the OS trust store): `homenet-pki` `Root CA` (`root/cacert.pem`) as the
     trusted anchor and **`PiPi CA`** (`pipi/cacert.pem`, `[ CA_pipi ]`) as the
     signing intermediate (`ssl_verify_client on; ssl_verify_depth 2;`).
   * Client CSRs are signed by `PiPi CA` with `copy_extensions = none` (untrusted
     CSR attributes/extensions are discarded), `basicConstraints = CA:FALSE`,
     `keyUsage = digitalSignature` (at minimum), **`extendedKeyUsage = clientAuth`**,
     and **`subjectAltName = email:<identity>`**.
   * **Revocation:** Root and PiPi CRLs (`ssl_crl` in `nginx`, plus optional
     `[http] crl` checked directly by `nw-gishd` by mtime) are synced to the
     server so temporary or discarded client certs can be revoked immediately.

2. **Proxy & Socket Isolation:**
   * `nginx` terminates TLS, validates the chain and CRL, overwrites
     `X-SSL-Client-Verify`, `X-SSL-Client-Cert` (`$ssl_client_escaped_cert`), and
     `X-Real-IP` (`$remote_addr`), and proxies to `/run/nw-gishd/http.sock`.
   * `/run/nw-gishd/http.sock` (`0660 git:nginx`) is **strictly separate** from
     `/run/nw-gishd/sock` (`0600 git:git`). The HTTP socket only accepts Smart HTTP
     requests and never accepts `Session`, `Lock`, `Sync`, or admin RPCs.

3. **Certificate Verification & Identity Extraction (`nw-gishd`):**
   * Requires `X-SSL-Client-Verify: SUCCESS` and a valid percent-decoded leaf PEM.
   * Verifies X.509 `keyUsage` (`digitalSignature` when present) and
     `extendedKeyUsage` contains `id-kp-clientAuth` (`1.3.6.1.5.5.7.3.2`).
   * Checks the synced CRL (if configured) against the cert's serial and issuer.
   * Extracts `<identity>` from the configured field (default `SAN email:<identity>`,
     with `Subject CN` as display name if present) → sets `REMOTE_USER`,
     `REMOTE_NAME`, and `REMOTE_IDENT`, and resolves `X-Real-IP` via `gish-dns`.

4. **Dispatch, ACL, Locking, and Audit:**
   * The repository path is normalized with `check_directory`; internal admin/meta
     repos (`[admin] repo`, `[meta] store`) are unconditionally refused over HTTP.
   * Only `GET .../info/refs?service=git-{upload,receive}-pack`,
     `POST .../git-upload-pack` (`R_OK`), and `POST .../git-receive-pack`
     (`W_OK | A_OK`) are routed to `git-http-backend` (`GIT_HTTP_EXPORT_ALL=1`,
     `-c http.receivepack=true`). Repos shared with untrusted parties should leave
     `shell.permission` unset so unknown certs are denied by default.
   * `POST .../git-receive-pack` takes the same per-repo FIFO lock + `flock`,
     journal entry, before/after ref snapshot, `NW_GISHD_AUDIT=1`, `store-meta`
     commit, mirror fetch, GC anchor, and background `gc --auto` as SSH.
   * Meta commits record `"Receive pack via http transport"` with the cert's
     identity as author and the configurable `[http] committer_name` /
     `committer_email` (e.g. `www@<nodename>.<domain>`) as committer.

---

## 4. Locking

* In-daemon per-repo FIFO lock. Readers (`upload-pack`, `upload-archive`) take no
  lock. Writers (`receive-pack`, `fancy` commits, rollbacks, admin commands, meta
  writes) take it exclusively.
* The daemon also holds `~git/lock/<escaped>.lock` (same scheme as today). That fd is
  inherited **only** by the receive-pack child, so an orphaned push still holds the
  lock across a daemon crash, and crash recovery blocks on it.
* Shell users can opt in with `nw-gishctl lock pub/x.git -- git …`.
* Waiters see who they're waiting on:

  ```
  nw-gish: pub/dotfiles.git is busy: receive-pack by ethan@RCs-T480s.tails.endfind.me (4s)
  nw-gish: you are #2 in line; waiting up to 120s
  ```

---

## 5. Identities, keys, ACL (`~git/my/self.git`)

This part is unchanged from revision 1 apart from names and paths. In summary:

* `self.git` `main`: `hosts.toml`, `identities/<id>.toml` (name, email, host rules,
  `[[key]]` entries with `state = active|disabled`), `repos.toml` (per-repo ACL letters +
  `mirror` override).
* **Admin = the `s` bit on `my/self.git` itself.** There is no separate `role` field. Whoever
  holds `s` on the repo that holds the ACLs can change the ACLs. That grants the PTY,
  `fancy`, key management, repo creation, and a direct `git push` to `self.git` (validated
  by `nw-gish-hook pre-receive`: the TOML must parse, keys must parse, and you can't remove
  the last admin). `~git/my` is mode `0700`; the daemon creates it that way and re-checks
  it on start.
* **Per-repo `s` ≠ admin.** It keeps today's powers on that one repo (`setacl`, `describe`,
  `setbranch`), plus **rollback**, which is what force-pushing `refs/info/rpi-self` let them
  do anyway. But it's a plain command (`ssh git@host rollback pub/x.git <meta-commit>`),
  never a TUI. `nw-gish-keys` emits `pty` only for admin keys, and `nw-gish` refuses a PTY
  session from anyone else even if sshd allocated one.
* Every key or ACL change is a commit, authored by the acting identity.
* `self.git` is itself a managed repo, so its pushes and `fancy` commits are audited
  into `info.git` like any other repo's (§9).
* `nw-gish-keys` emits `restrict[,pty],command="/srv/git/bin/nw-gish --fp …"` for
  active keys, `from="CIDR,…"` for pure-CIDR host rules, and nothing for disabled keys.
  If the daemon is unreachable it falls back to reading `self.git` directly.
  * sshd requires the `AuthorizedKeysCommand` binary and every directory above it to be
    root-owned and not group/world-writable. `/srv/git/bin` already is.
* Importers: `nw-gishctl import-keys ~git/.ssh/authorized_keys` and
  `nw-gishctl import-acl` (sweeps `shell.*.permission`).

### 5.3 Host ACL: subdomain-sensitive and identity-centric

Rules are matched on DNS label boundaries against the **forward-confirmed** name, or
as CIDRs against the peer IP:

| pattern | matches | doesn't match |
|---|---|---|
| `ad.wisc.edu` | `ad.wisc.edu`, `x.ad.wisc.edu` | `bad.wisc.edu` |
| `local` | `RCs-T480s.local` | `localhost` |
| `=RPi-4B.local` | exactly that name | `x.RPi-4B.local` |
| `100.64.0.0/10` | peer IP in the CIDR | |
| `unresolved` | peers without an FCrDNS name | |

Rules are collected from the key level, then the identity level, then the global level.
**The most specific match wins.** Ties go to the earlier level, and within a level
`deny` beats `allow`. With no match, the global `default` applies (shipped as `deny`).

### 5.4 Permission letters

`r w x a s` are unchanged in meaning, but **`a` is finally enforced**:
`nw-gish-hook pre-receive` rejects non-fast-forward updates and deletions unless the
identity has `w`. You mentioned that in practice `a` has meant `w` so far, so
`import-acl` will **list every grant containing `a` without `w`** for you to decide on
before cutover. Otherwise someone who has been force-pushing on an `a` grant gets
surprised.

`refs/info/*` can't be pushed by anyone. The daemon is the only writer.

---

## 6. Auditing by state diff

```
lock(repo)
journal.write(Pending{session, identity, peer, command, refs_before})        # fsync
status = spawn(git-receive-pack <repo>).wait()                              # own session; inherits flock
refs_after = snapshot(repo)
if changed or status != 0: meta.commit(repo, delta(refs_before, refs_after))
journal.remove(session); unlock(repo); gc --auto
```

* **Crash recovery:** on startup, each journal entry → flock the repo (waits for orphans) →
  diff → meta commit with `Recovered-by: nw-gishd after restart`.
* **Drift detection:** before every exclusive operation, and when a super shell or
  `fancy` session ends, live refs are compared with the last audited snapshot. Any
  difference is recorded first as an `out-of-band change detected` meta commit.
* **gc vs rollback:** `refs/info/anchor` is an octopus chain
  `[previous anchor, new tips…]` that keeps every audited tip reachable. It lives
  inside the repo (that's where the objects are) and is hidden.

### 6.1 Message format

**Branches (and everything that isn't a tag): byte-identical to today's
`post-receive`.**

```
Receive pack via ssh transport

updated:
  refs/heads/master 9a6b7fc..d3ed50f (+1)
   2 files changed, 41 insertions(+), 3 deletions(-)

Submitted-by: Ethan Meng <ethan>
From: 100.83.157.49:51022 (RCs-MacBook-Pro.tails.endfind.me)
Host: 100.76.12.54:22 (RPi-4B.tails.endfind.me)
```

**Tags get their own rendering.** Today they fall through the regex and come out as a
bare `0000000..3f2a1b9`. A diffstat makes no sense for a tag. What you want to know is
what the tag points at, and whether it *moved*:

```
created:
  refs/tags/v2026.11.21 3f2a1b9 (annotated) -> commit d3ed50f "rel"
   5 commits since v2026.11.01

updated:
  refs/tags/latest 1a2b3c4..5d6e7f8 (lightweight)
   MOVED: commit 1a2b3c4 "old" -> commit 5d6e7f8 "new" (+3)

deleted:
  refs/tags/v0.9 9e8d7c6 (annotated) -> commit 0f1e2d3 "release 0.9"
```

* `(annotated)`/`(lightweight)`, peeled target type, short hash and subject.
* `N commits since <previous tag>` comes from `git describe --tags --abbrev=0 <commit>^`.
* A moved tag gets a loud `MOVED:` line and the `(-a+b)` count between old and new
  peeled commits. That's the one case where a count matters.
* Tags pointing at trees or blobs say so (`-> tree 4b825dc`).

---

## 7. `fancy`

### 7.1 Two modes, chosen by cwd

| cwd | mode | default screen | what it operates on |
|---|---|---|---|
| inside a git dir (walk up until `HEAD`+`config`+`objects`) | **local** | `meta` for that repo | that repo: refs, meta history, ACL, describe, branch, rollback |
| anywhere else under `home` | **global** | `repos`, prefix pre-filled with the cwd's path (`cd ~git/pub; fancy` → `/pub/`) | all repos: list, create, cross-repo audit timeline, identities, hosts, sessions |
| outside `home` | global | `repos`, unfiltered | |

`fancy-<screen>` overrides the default. `l`/`Enter` on a repo row in global mode
enters local mode for that repo, as if you'd `cd`'d there, and `h` goes back.

### 7.2 Keys and prefix search

These are vi keys, as in revision 1: `j k gg G ^d ^u h l / n N Space v : u ^r ? ZZ ZQ :q :q!`.

**Prefix search** (`/`) is strictly prefix, never fuzzy:

* Live narrowing to rows whose key **starts with** the query, with smartcase. The
  matched prefix is underlined.
* With a `/` in the query, each segment must be a prefix of the corresponding path
  segment, so `pu/do` matches `pub/dotfiles.git`.
* `Tab` extends the query to the longest common prefix of the matches.
* `Enter` keeps the filter, `Esc` drops it, and `n`/`N` walk matches in `:set nofilter`
  mode.
* Rows are kept sorted, so a query is a binary search plus a scan: O(log n + k).

### 7.3 Edits are staged in a grafted git dir until you commit

Nothing `fancy` does touches a real repo until you commit. When local mode starts
editing, it creates a staging git dir:

```
~git/var/stage/<session>/<escaped-repo>.git/
  objects/info/alternates   → <real repo>/objects      (graft: all history visible, nothing copied)
  HEAD  config  description  packed-refs                (copied from the real repo)
  refs/                                                 (empty; packed-refs holds them all)
  BASE                                                  (refs + file hashes of the real repo at copy time)
  COMMIT_EDITMSG
```

* Every edit (rollback to meta `#N`, setbranch, describe, ACL, delete/move a ref) is
  applied to the **stage**, not the repo. The title bar shows `[+]`, and the pane
  `:diff` shows stage vs BASE.
* Because it's a real git dir, `!` opens a shell with `GIT_DIR` set to the stage. Any
  git command you run there, even an `update-ref` by hand, joins the same transaction.
  New objects land in the stage's own `objects/`.
* The stage is on disk, so a crashed or disconnected `fancy` finds it on the next start
  and asks the vim swap-file question: `[R]ecover, [D]elete, [Q]uit`.
* ACL edits live in the same transaction. `fancy` stages a `repos.toml` change against
  `self.git` alongside the repo stage, and both are applied by the commit.

**Commit** (`:w`, `ZZ`):

1. `fancy` writes `COMMIT_EDITMSG`. It pre-fills the delta in the normal message format
   (§6.1), followed by `#` comment lines showing the full stage-vs-BASE diff, the
   repo, and who you are, git-commit style.
2. It suspends the TUI and runs `$VISUAL`/`$EDITOR`, falling back to `vi` (vim on the Pi).
   It's not sandboxed: `fancy` users are supers.
3. Comments are stripped. An empty message aborts and keeps the stage.
4. It sends an RPC: `Apply{repo, stage, base, message}`. The daemon, under the lock:
   * runs a drift check (real == BASE?). If something moved, it refuses and `fancy`
     offers **rebase stage onto current** (per ref: unchanged in stage → take the new
     value; changed in both → conflict, which you pick);
   * copies any new objects (stage `objects/` → repo, via `git fetch` from the stage of
     the new tips);
   * runs `git update-ref --stdin` with old-value checks for every ref (atomic, CAS);
   * atomically renames `HEAD`, `description` and `config` into place;
   * writes the meta commit **with your edited message, verbatim**, plus the standard
     trailers (`Submitted-by`, `Session`);
   * updates the anchor and removes the stage.

`:q!` discards the stage. The snapshot tree in the meta commit is always the
authoritative record. The message is yours to write.

### 7.4 Screens

The mockups from revision 1 still apply. The renames are `gish` → `fancy` in the title
bar, which now shows `fancy ─ git.rapidcow.org ─ global` or `─ local: pub/gish.git [+]`.

* **repos** (global): path, HEAD, last push (who@host, age), mirror on/off, lock
  state. `c`/`:new` opens `fancy-new`.
* **new**: a form for path (Tab completes by prefix), description (required unless
  `:set blank`), default branch, object format, mirror meta in repo (default from
  config), template and initial ACL. It shows the plan, and `ZZ` creates it. That's
  `~/bin/init`'s parameters with nothing to remember.
* **meta** (local): the meta history from `info.git` `refs/meta/<path>`. The bottom pane
  shows the selected entry's message, or its diff against **the stage**. `R` stages
  a rollback to that entry.
* **audit** (global): a merged timeline of every `refs/meta/*` in `info.git`
  (newest first, prefix-searchable by repo path), plus `:drift` to scan all repos for
  out-of-band changes.
* **ids**: identities × keys with last-seen host/age. `⚠` marks keys whose last-seen
  host is now denied. `Space`/`v` mark keys; `D` disable, `E` enable, `X` delete,
  `A` add. These edits stage against `self.git`, and `:w` goes through the same
  editor → commit flow.
* **hosts**: global rules plus an evaluator: type a name or IP and see which rule wins
  at each level.
* **sessions**: live sessions and lock queues. `K` terminates a session, and its audit
  still completes.

---

## 8. rDNS with real TTLs

* `hickory-resolver` uses the `config.toml` nameservers.
* **Forward-confirmed**: the A/AAAA set of the PTR name must *contain* the peer.
* Positive results are cached for `min(PTR, A/AAAA TTL)`, clamped to 30 s–1 d.
  Negative results are cached by SOA minimum, clamped to 10 s–5 min.
* An ACL decision waits at most 1.5 s, then treats the peer as `unresolved`.
* `nw-gishctl dns` lists the cache with remaining TTLs, and `dns flush [name]`
  flushes it.

> **Still open in the Perl:** `MY_gethostbyaddr` compares with `==` on packed
> addresses, which is effectively always true, so forward confirmation never rejects
> anything. Change `==` to `eq` (two places) in `bin/sh` regardless of this project.

---

## 9. Meta storage: central `info.git`, optional in-repo mirror

* **`~git/my/self/info.git` records every managed repo, always.** Each repo has its
  own ref, named after its path:

  ```
  refs/meta/pub/gish.git
  refs/meta/pub/dotfiles.git
  refs/meta/usr/ethan/backup.git
  refs/meta/my/self.git
  ```

  Repos are told apart **by ref name only**. Commit messages are exactly what was
  written (§6.1, §7.3), with no repo-name prefixes. Path segments that
  `git check-ref-format` would reject are %-escaped. A repo may not be created at a path
  that is a directory-prefix of another repo, which avoids ref D/F conflicts (and
  repos-inside-repos).
* **Mirror** (`[meta] mirror`, overridable per repo in `repos.toml`): when on,
  `[meta] ref` (configurable per site: e.g. `refs/info/rdk-self` on `git.rapidcow.org`,
  `refs/info/rpi-self` on `rpi-4b`) inside the repo is kept **identical** to
  `info.git`'s ref. These are the same commit objects, not copies. The daemon writes
  the commit into `info.git`, then runs
  `git -C <repo> fetch <info.git> refs/meta/<path>:<meta.ref>` **without `+`**, so
  git itself refuses any non-fast-forward and the mirror can only ever move forward.
  * Turning mirroring on later just fetches the whole history in.
  * Turning it off leaves the in-repo ref where it is, frozen, and says so in a meta
    commit.
  * Either way, `uploadpack.hideRefs = refs/info` is set, so clients never see it.
* Snapshot trees (packed-refs, config, description, HEAD) are written into `info.git`'s
  object store. `store-meta`'s split between `top` (what to snapshot) and `repo`
  (where the objects go) already supports this.
* **Migration:** `nw-gishctl import-meta` fetches every existing
  `refs/info/rpi-self` into `info.git` as `refs/meta/<path>`. Same objects, so the
  mirror invariant holds from day one and no history is rewritten.

---

## 10. On-disk layout

```
/srv/git/bin/                 nw-gish nw-gishd nw-gish-keys nw-gish-hook nw-gishctl fancy fancy-* (+ old scripts until cutover)
/etc/nw-gish/config.toml      site config (root-owned)
/etc/init.d/nw-gishd  /etc/conf.d/nw-gishd
/var/db/git/                  git's HOME
  pub/ usr/…                  repos
  my/self.git                 identities, keys, ACL, host rules
  my/self/info.git            central meta record (refs/meta/<path>)
  var/journal/                pending audits
  var/stage/<session>/        fancy staging git dirs
  var/seen.json               last-seen per key
  lock/                       flock files (as today)
/run/nw-gishd/sock
/run/nw-gishd/http.sock       # optional HTTP mTLS socket (0660 git:nginx)
/etc/nw-gish/client-crl.pem   # optional synced Root + PiPi CRL
/var/log/git/nw-gishd.log
```

---

## 11. Phases

Each phase is cut over by changing one line (the sshd `command=`, or the
`authorized_keys` entry), and switched back the same way.

| # | Deliverable |
|---|---|
| 1 | Workspace skeleton, `config.toml`, OpenRC unit, APKBUILD. `nw-gishd` + `nw-gish`: dispatch, locking, audit-by-diff, journal and recovery, FCrDNS with TTL cache, anchor chain. Still reads today's `authorized_keys` comments and repo-config ACLs, and writes meta through the existing Perl `store-meta` into `info.git` + mirror. Tag rendering (§6.1). |
| 1b | HTTP mTLS (`git.rapidcow.org` first): separate `http.sock`, X.509 PEM check (`clientAuth` EKU + `digitalSignature`), CRL check, `SAN email:<identity>`, configurable `[meta] ref` (`refs/info/rdk-self`) and HTTP committer (`www@<nodename>.<domain>`), `git-http-backend` wrapped in the §4/§6 lock + audit pipeline. |
| 2 | `self.git`, `nw-gish-keys`, `nw-gish-hook` (real append-only), importers, host ACL. Native `store-meta` port, checked byte-for-byte against the Perl on real repos. |
| 3 | `fancy`, read-only: global/local modes, `repos`, `meta`, `audit`, `ids`, `hosts`, `sessions`, prefix search. |
| 4 | `fancy` edits: staging dirs, editor → commit → apply, rebase-on-drift, swap-file recovery, `fancy-new`, rollback, key/ACL editing. |
| 5 | Super PTY sessions via `nw-gish`, end-of-session drift detection, optional session recording. |

---

## 12. Decisions log

1. Install **only** into `/srv/git/bin` (programs) and `/srv/git/cmd` (the ssh-visible
   commands, replacing `git-shell-commands/`). Never `/usr/bin` or `/usr/local/bin`.
   Local uid git counts as admin.
2. Admin = `s` on `my/self.git`, which may also push to it. `~git/my` is `0700`.
3. Per-repo `s` may roll back that repo through a plain command, never a PTY or TUI.
4. Last-seen per key is **ephemeral**: `~git/var/seen.json`, rewritten at most once a
   minute, never committed. Commits stay event-bound (a push, an edit, a key change), not
   time-bound. The daemon log already records every session with its key and peer, so
   `seen.json` can be rebuilt from it.
5. **HTTP mTLS is for `git.rapidcow.org` first** and is **stateless push/pull only**
   (untrusted external clients; no `cmd/` or PTY). `nginx` verifies the custom
   `homenet-pki` Root + `PiPi CA` chain + CRL and forwards `$ssl_client_escaped_cert`
   over a separate `http.sock`; `nw-gishd` enforces `clientAuth` EKU, reads identity
   from `SAN email:<identity>`, and records meta commits using a configurable
   committer (`www@<nodename>.<domain>`) and configurable `[meta] ref`
   (`refs/info/rdk-self` vs `refs/info/rpi-self`).

## 13. Phase 1 implementation notes

* **No tokio, no hickory.** The daemon is std threads (a thread per session; there are
  never more than a handful), and DNS is a small built-in client (PTR/A/AAAA over UDP,
  name compression, SOA negative TTLs), about 300 lines that are easy to read. Runtime
  crates: `serde`, `serde_json`, `toml`, `libc`.
* The old `post-receive` hook stays installed in every repo's template. `nw-gishd` sets
  `NW_GISHD_AUDIT=1` for receive-pack, and `bin/post-receive` exits early when it sees
  that, so there's no double audit during cutover. Everything else in the hooks (the
  `refs/info` guard in `update`, `post-update`) still runs.
* The `cmd/` admin scripts still write their audit into the in-repo ref through
  `shell-audit`. After they exit (under the lock), the daemon fast-forwards `info.git` from
  the in-repo ref, so the two stay identical until those commands go native in phase 2.
* `nw-gishctl lock <repo> -- cmd…` is audited too: it snapshots at lock and at release, and
  records `Local change via nw-gishctl lock` with the command line as a trailer.
