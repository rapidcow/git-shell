#!/usr/bin/env bash
# End-to-end test: real git clients talking to nw-gish through a fake
# ssh that sets up what sshd would (SSH_CONNECTION, SSH_USER_AUTH,
# SSH_ORIGINAL_COMMAND), a real nw-gishd, the real Perl store-meta and
# the old hooks.
#
#   tests/e2e.sh            (after `cargo build`)
#
# Needs perl with RdKw::IPC::Unix (for store-meta).
set -u
here=$(cd "$(dirname "$0")/.." && pwd)
legacy=$(cd "$here/../rpi-4b/srv/git" && pwd)
bin=$here/target/debug
T=$(mktemp -d "${TMPDIR:-/tmp}/nw-gish-e2e.XXXXXX")
# macOS's /usr/bin/git is an xcrun shim costing ~150ms per spawn; use the
# real binary so store-meta's many spawns don't dominate the run.
if real=$(xcrun --find git 2>/dev/null); then PATH=$(dirname "$real"):$PATH; fi
pass=0 fail=0
daemon_pid=

cleanup() {
	[ -n "$daemon_pid" ] && kill "$daemon_pid" 2>/dev/null && wait "$daemon_pid" 2>/dev/null
	if [ "$fail" -eq 0 ] && [ -z "${KEEP:-}" ]; then rm -rf "$T"; else echo "kept $T"; fi
}
trap cleanup EXIT

ok()   { pass=$((pass + 1)); printf '  ok   %s\n' "$1"; }
bad()  { fail=$((fail + 1)); printf '  FAIL %s\n' "$1"; [ $# -gt 1 ] && printf '%s\n' "$2" | sed 's/^/       | /'; }
check() { # check NAME COMMAND...
	local name=$1; shift
	local out
	if out=$("$@" 2>&1); then ok "$name"; else bad "$name" "$out"; fi
}
contains() { # contains NAME HAYSTACK NEEDLE
	case $2 in *"$3"*) ok "$1" ;; *) bad "$1" "expected to find: $3
in:
$2" ;; esac
}

home=$T/home
mkdir -p "$home/.ssh" "$home/pub" "$T/cmd" "$T/template/hooks" "$T/clients"
export HOME=$T/clients        # keep the user's ~/.gitconfig out of it
export GIT_CONFIG_NOSYSTEM=1
git config --global user.name "Client Person"
git config --global user.email client@example.org
git config --global init.defaultBranch master
git config --global advice.detachedHead false

cat >"$home/.ssh/authorized_keys" <<'EOF'
# test keys
restrict,pty ssh-ed25519 AAAAtester Test User <tester>
ssh-ed25519 AAAAnobody nobody@elsewhere
EOF

# --- template: the old hooks, pointed at this checkout ---
cat >"$T/template/hooks/pre-update" <<'EOF'
#!/bin/sh
git update-server-info
git pack-refs --all
EOF
cat >"$T/template/hooks/post-receive" <<EOF
#!/bin/sh
exec perl "$legacy/bin/post-receive" --bin "$legacy/bin/store-meta" --ref refs/info/rpi-self
EOF
cp "$legacy/bin/update" "$T/template/hooks/update"
chmod +x "$T/template/hooks/"*

cat >"$T/cmd/myip" <<'EOF'
#!/bin/sh
printf '%s\n%s\n' "$SSH_CONNECTION_PEERADDR" "$SSH_CONNECTION_PEERPORT"
EOF
chmod +x "$T/cmd/myip"

cat >"$T/config.toml" <<EOF
[server]
hostname = "test.invalid"
home = "$home"
cmd = "$T/cmd"
path = "$PATH"
[meta]
store_meta = "$legacy/bin/store-meta"
[dns]
system_fallback = false
[lock]
timeout = 60
[log]
path = "$T/nw-gishd.log"
[daemon]
socket = "$T/run/sock"
drain = 5
EOF
export NW_GISH_CONFIG=$T/config.toml

# --- fake ssh (GIT_SSH_VARIANT=simple: argv is HOST COMMAND) ---
cat >"$T/fakessh" <<EOF
#!/bin/sh
shift
key=\${FAKE_KEY:-AAAAtester}
printf 'publickey ssh-ed25519 %s\n' "\$key" >"$T/auth.\$\$"
SSH_USER_AUTH="$T/auth.\$\$" \\
SSH_CONNECTION="\${FAKE_CONN:-192.0.2.10 50000 192.0.2.1 22}" \\
SSH_ORIGINAL_COMMAND="\$*" \\
exec "$bin/nw-gish"
EOF
chmod +x "$T/fakessh"
export GIT_SSH="$T/fakessh" GIT_SSH_VARIANT=simple

newrepo() { # newrepo PATH [ACL]
	git init -q --bare --template="$T/template" "$home/$1"
	git --git-dir="$home/$1" config shell.tester.permission "${2-rwxs}"
}

start_daemon() {
	"$bin/nw-gishd" --config "$T/config.toml" &
	daemon_pid=$!
	# not just -S: a killed daemon leaves its socket file behind, and a
	# restarted one recovers the journal before it binds
	for _ in $(seq 600); do "$bin/nw-gishctl" status >/dev/null 2>&1 && return 0; sleep 0.1; done
	echo "daemon did not start"; cat "$T/nw-gishd.log"; exit 1
}

meta()  { git --git-dir="$home/my/self/info.git" "$@"; }
mref()  { echo "refs/meta/$1"; }

start_daemon
echo "nw-gish e2e in $T"

# ------------------------------------------------------------------
echo "== first push"
newrepo pub/x.git
git init -q "$T/w" && cd "$T/w" || exit 1
echo one >a && git add a && git commit -qm one
out=$(git push -q fake:pub/x.git master 2>&1); rc=$?
[ $rc -eq 0 ] && ok "push succeeds" || bad "push succeeds" "$out"
msg=$(meta log -1 --format=%B "$(mref pub/x.git)" 2>&1)
contains "meta commit in info.git" "$msg" "Receive pack via ssh transport"
contains "created: line, post-receive format" "$msg" "created:
  refs/heads/master 0000000..$(git rev-parse --short HEAD) (+1)
   1 file changed, 1 insertion(+)"
contains "trailers" "$msg" "Submitted-by: Test User <tester>
From: 192.0.2.10:50000
Host: 192.0.2.1:22
Session: "
check "author is the pusher" test "$(meta log -1 --format='%an <%ae>' "$(mref pub/x.git)")" = "Test User <tester>"
check "mirror == info.git" test "$(git --git-dir="$home/pub/x.git" rev-parse refs/info/rpi-self)" = "$(meta rev-parse "$(mref pub/x.git)")"
check "old post-receive stood down (one meta commit)" test "$(meta rev-list --count "$(mref pub/x.git)")" = 1
check "anchor holds the tip" git --git-dir="$home/pub/x.git" merge-base --is-ancestor master refs/info/anchor
check "anchor is hidden" sh -c "! git ls-remote fake:pub/x.git | grep -q refs/info/anchor"
check "journal is empty" sh -c "! ls '$home/var/journal/'*.json 2>/dev/null"

# ------------------------------------------------------------------
echo "== branch messages are byte-identical to the old post-receive"
old=$(git rev-parse HEAD)
printf 'two\nthree\n' >>a && echo b >b && git add a b && git commit -qm two
new=$(git rev-parse HEAD)
git push -q fake:pub/x.git master 2>/dev/null
cat >"$T/dump-args" <<'EOF'
#!/bin/sh
for a; do printf '%s\0' "$a"; done >"$DUMP"
EOF
chmod +x "$T/dump-args"
DUMP=$T/args GIT_DIR=$home/pub/x.git SSH_CONNECTION_HOST=h SSH_CONNECTION_FROM=f \
	REMOTE_NAME=n REMOTE_USER=u REMOTE_IDENT=i \
	perl "$legacy/bin/post-receive" --bin "$T/dump-args" --ref refs/x <<EOF
$old $new refs/heads/master
EOF
# the -m argument that starts with "updated:" (arguments are NUL-separated)
expected=$(perl -0ne 'chomp; print if /^updated:/' "$T/args")
actual=$(meta log -1 --format=%B "$(mref pub/x.git)" | sed -n '/^updated:/,/^$/p' | sed '$d')
[ "$expected" = "$actual" ] && ok "updated: paragraph matches" || bad "updated: paragraph matches" "perl:
$expected
nw-gishd:
$actual"

# ------------------------------------------------------------------
echo "== tags"
git tag -a -m "release one" v1 HEAD~1
git tag light HEAD
git push -q fake:pub/x.git v1 light 2>/dev/null
msg=$(meta log -1 --format=%B "$(mref pub/x.git)")
contains "annotated tag" "$msg" "refs/tags/v1 $(git rev-parse --short v1) (annotated) -> commit $(git rev-parse --short v1^{}) \"one\""
contains "since line" "$msg" "1 commit, no earlier tag"
contains "lightweight tag" "$msg" "refs/tags/light $(git rev-parse --short light) (lightweight) \"two\""
git tag -f light HEAD~1 >/dev/null
git push -q -f fake:pub/x.git light 2>/dev/null
msg=$(meta log -1 --format=%B "$(mref pub/x.git)")
contains "moved tag" "$msg" "MOVED: commit $(git rev-parse --short HEAD) \"two\" -> commit $(git rev-parse --short HEAD~1) \"one\" (-1)"
git push -q fake:pub/x.git :refs/tags/v1 2>/dev/null
msg=$(meta log -1 --format=%B "$(mref pub/x.git)")
contains "deleted tag" "$msg" "deleted:
  refs/tags/v1 $(git rev-parse --short v1) (annotated) -> commit"
check "deleted tag object kept for rollback" git --git-dir="$home/pub/x.git" rev-parse -q --verify "refs/info/keep/$(git rev-parse v1)"

# ------------------------------------------------------------------
echo "== access control"
newrepo pub/private.git ""
out=$(FAKE_KEY=AAAAtester git ls-remote fake:pub/private.git 2>&1)
contains "read denied" "$out" "tester is not authorized to read \"pub/private.git\" (R_OK)"
out=$(FAKE_KEY=AAAAunknown git ls-remote fake:pub/x.git 2>&1)
contains "unknown key: internal error only" "$out" "internal error, sorry"
out=$(git ls-remote fake:../../etc 2>&1)
contains "traversal refused" "$out" "error: too many .."
out=$("$T/fakessh" host "" 2>&1)
contains "hello for no command" "$out" "Hello Test User. You've successfully authenticated to test.invalid"
contains "hello lists commands" "$out" "myip"
out=$("$T/fakessh" host "myip" 2>&1)
contains "cmd/ commands run with SSH_CONNECTION_*" "$out" "192.0.2.10
50000"
printf 'publickey ssh-ed25519 AAAAtester\n' >"$T/auth.direct"
out=$(SSH_USER_AUTH=$T/auth.direct SSH_CONNECTION="192.0.2.10 50000 192.0.2.1 22" \
	SSH_ORIGINAL_COMMAND=myip "$bin/nw-gish" -c "$bin/nw-gish" 2>&1)
contains "ForceCommand + login shell: SSH_ORIGINAL_COMMAND wins over -c" "$out" "192.0.2.10"
out=$(env -u SSH_ORIGINAL_COMMAND SSH_USER_AUTH=$T/auth.direct SSH_CONNECTION="192.0.2.10 50000 192.0.2.1 22" \
	"$bin/nw-gish" -c myip 2>&1)
contains "login shell alone: -c is the command" "$out" "192.0.2.10"
out=$("$T/fakessh" host "rm -rf /" 2>&1)
contains "bad words refused" "$out" "invalid command: rm"
git --git-dir="$home/pub/x.git" config shell.tester.permission rw
out=$(git push fake:pub/x.git master:refs/info/sneaky2 2>&1)
contains "refs/info refused without s" "$out" "unless you are a super user"
git --git-dir="$home/pub/x.git" config shell.tester.permission rwxs

# ------------------------------------------------------------------
echo "== concurrent pushes queue and are each audited"
cat >"$home/pub/x.git/hooks/pre-receive" <<'EOF'
#!/bin/sh
cat >/dev/null
sleep 1
EOF
chmod +x "$home/pub/x.git/hooks/pre-receive"
before=$(meta rev-list --count "$(mref pub/x.git)")
pids=
for i in 1 2 3; do
	git push -q fake:pub/x.git "master:refs/heads/c$i" >"$T/push$i.out" 2>&1 &
	pids="$pids $!"
	sleep 0.2
done
wait $pids
after=$(meta rev-list --count "$(mref pub/x.git)")
check "three meta commits" test "$after" -eq $((before + 3))
contains "waiters are told who holds the lock" "$(cat "$T/push2.out" "$T/push3.out")" "pub/x.git is busy: git-receive-pack by tester from 192.0.2.10"
contains "and their place in line" "$(cat "$T/push3.out")" "in line; waiting up to 60s"
rm "$home/pub/x.git/hooks/pre-receive"

# ------------------------------------------------------------------
echo "== a dying daemon doesn't lose the audit"
cat >"$home/pub/x.git/hooks/pre-receive" <<'EOF'
#!/bin/sh
cat >/dev/null
sleep 2
EOF
chmod +x "$home/pub/x.git/hooks/pre-receive"
before=$(meta rev-list --count "$(mref pub/x.git)")
git push -q fake:pub/x.git master:refs/heads/crash >"$T/crash.out" 2>&1 &
pushpid=$!
sleep 0.7
kill -9 "$daemon_pid"; wait "$daemon_pid" 2>/dev/null; daemon_pid=
check "journal entry left behind" sh -c "ls '$home/var/journal/'*.json"
wait $pushpid
check "the push itself still landed" git --git-dir="$home/pub/x.git" rev-parse -q --verify refs/heads/crash
start_daemon
msg=$(meta log -1 --format=%B "$(mref pub/x.git)")
contains "recovered at restart" "$msg" "Recovered-by: nw-gishd after restart"
contains "with the original attribution" "$msg" "Submitted-by: Test User <tester>"
contains "and the change" "$msg" "refs/heads/crash 0000000.."
check "journal drained" sh -c "! ls '$home/var/journal/'*.json 2>/dev/null"
rm "$home/pub/x.git/hooks/pre-receive"

# ------------------------------------------------------------------
echo "== nw-gishctl"
out=$("$bin/nw-gishctl" status 2>&1)
contains "status" "$out" "nw-gishd 0.1.0 on test.invalid"
out=$(GIT_AUTHOR_NAME="Local Admin" GIT_AUTHOR_EMAIL=admin@pi \
	"$bin/nw-gishctl" lock pub/x.git -- git --git-dir="$home/pub/x.git" branch -D c1 2>&1)
contains "lock runs the command" "$out" "meta pub/x.git"
msg=$(meta log -1 --format=%B "$(mref pub/x.git)")
contains "local change audited" "$msg" "Local change via nw-gishctl lock"
contains "with the command" "$msg" "Command: git --git-dir=$home/pub/x.git branch -D c1"
contains "deleted: line" "$msg" "deleted:
  refs/heads/c1"
check "local author" test "$(meta log -1 --format=%an "$(mref pub/x.git)")" = "Local Admin"

# legacy history in the repository is adopted, same commits
newrepo pub/legacy.git
git --git-dir="$home/pub/legacy.git" update-ref refs/info/rpi-self "$(git --git-dir="$home/pub/x.git" rev-parse refs/info/rpi-self)" 2>/dev/null ||
	{ git push -q "$home/pub/legacy.git" master && GIT_AUTHOR_NAME=x perl "$legacy/bin/store-meta" -q -s -m legacy "$home/pub/legacy.git" refs/info/rpi-self; }
out=$("$bin/nw-gishctl" sync --all 2>&1)
contains "sync imports legacy meta" "$out" "pub/legacy.git: Imported"
check "same object, not a copy" test "$(meta rev-parse "$(mref pub/legacy.git)")" = "$(git --git-dir="$home/pub/legacy.git" rev-parse refs/info/rpi-self)"
check "my/ is 0700" test "$(stat -f %Lp "$home/my" 2>/dev/null || stat -c %a "$home/my")" = 700

echo
echo "$pass passed, $fail failed"
[ "$fail" -eq 0 ]
