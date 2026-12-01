# nw-gish

The new git shell. See [DESIGNd.md](DESIGNd.md) for the whole plan; this is
**phase 1**: the daemon, the shell in front of it, and `nw-gishctl`.

| program | what |
|---|---|
| `nw-gish` | the git user's shell (replaces `~git/bin/sh`): hands the session to the daemon |
| `nw-gishd` | runs git on the client's behalf, locks, audits by diffing refs, caches rDNS |
| `nw-gishctl` | `status`, `resolve ADDR`, `dns flush`, `lock REPO -- CMD`, `sync [REPO\|--all]` |

Everything installs into `/srv/git/bin`; config is `/etc/nw-gish/config.toml`
(see [`dist/config.toml`](dist/config.toml)).

## Build

```sh
cargo build --release                 # here
cargo test                            # unit tests
tests/e2e.sh                          # after `cargo build`: real git clients
                                      # end to end (needs perl + RdKw::IPC::Unix)
```

For the Pi: `abuild -r` in `dist/` (Alpine, natively), or cross-build with
`cargo zigbuild --release --target aarch64-unknown-linux-musl`.

## What changes in phase 1

* **Audit**: `nw-gishd` snapshots refs, runs `git-receive-pack` as its own
  child in its own session, snapshots again, and writes the difference as a
  meta commit. A client disconnect or a SIGHUP from sshd can't stop it. A
  journal entry (`~git/var/journal/`) covers a daemon crash: it's audited at
  the next start, with `Recovered-by:`.
* **Where meta goes**: `~git/my/self/info.git`, ref `refs/meta/<repo path>`, for
  every repository. `refs/info/rpi-self` in the repository is a mirror holding
  the *same commits*, moved only by fast-forward fetches. Turn it off per
  repository with `git config nwgish.mirror false`. Existing in-repository
  histories are adopted as-is (`nw-gishctl sync --all`).
* **Messages**: branch lines are byte-identical to the old `post-receive`
  (checked by the e2e test). Tags now say what they point at, and a moved tag
  says `MOVED:`. New trailer: `Session:` (matches the log).
* **Locks**: a FIFO queue per repository; waiters are told who holds it and
  their place in line. The old flock files are still taken, so `flock`-ing
  tools line up too.
* **rDNS**: cached for the record's real TTL, and *actually* forward-confirmed.
  The Perl's `==` on packed addresses confirmed nearly anything.
* **Kept from before**: identities from `authorized_keys` comments, ACLs from
  `shell.<id>.permission` in each repository's config, the command scripts,
  the template hooks (the old `post-receive` stands down when `NW_GISHD_AUDIT`
  is set), and `store-meta` (still the Perl one).
* `receive.autoGc` is set to `false` on audited repositories; the daemon runs
  `git gc --auto` itself after releasing the lock. `uploadpack.hideRefs` gets
  `refs/info/anchor` and `refs/info/keep`, the refs that keep rollback targets
  alive.

## Cutover on the Pi

1. Install `nw-gish` (needs `git-shell` with the `post-receive` stand-down,
   from this same commit).
2. Edit `/etc/nw-gish/config.toml` (hostname, nameservers).
3. `rc-update add nw-gishd default && rc-service nw-gishd start`, then
   `nw-gishctl status` (as git) and `nw-gishctl sync --all` to adopt the
   existing meta histories into `info.git`.
4. Point sshd at it:
   ```
   Match User git
       ForceCommand /srv/git/bin/nw-gish
   ```
   (or set the git user's login shell to `/srv/git/bin/nw-gish`; either works,
   and so does both.) Then `rc-service sshd reload`.

**Rolling back** is changing that line back to `/srv/git/bin/sh`. Nothing
nw-gish wrote gets in the old shell's way: `info.git` is simply not updated
while the old one runs, and `nw-gishctl sync` adopts whatever it wrote in the
meantime.
