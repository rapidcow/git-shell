/*
 * gish -- setuid-git launcher.
 *
 * Installed as /usr/local/sbin/gish, owned by git:git, mode 6750 (setuid
 * *and* setgid: without root we cannot setgid() to a group we only hold
 * as a supplementary one), so only members of the git group can run it
 * at all.  It becomes the git user with a clean environment:
 *
 *   gish            drops into an interactive /bin/ash
 *   gish CMD ARGS   runs CMD ARGS
 *
 * HOME/USER/LOGNAME are those of git; the caller's identity survives
 * only as GIT_AUTHOR_NAME / GIT_COMMITTER_NAME (their GECOS name), so
 * commits made from the shell are still attributed to them.
 *
 * This is for convenience, not a security boundary: the caller is
 * already trusted enough to be in the git group.
 */
#define _GNU_SOURCE
#include <errno.h>
#include <grp.h>
#include <pwd.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <unistd.h>

#define GIT_USER "git"
#define SHELL_PATH "/bin/ash"
#ifndef HAVE_SETPROGNAME
/* Minimal stand-in for BSD setprogname()/getprogname() (cf. libbsd). */
static const char *progname = "gish";

static void setprogname(const char *path)
{
	if (!path || !*path)
		return;
	/* strrchr() returns const char * given a const char * (C23) */
	const char *slash = strrchr(path, '/');
	progname = slash ? slash + 1 : path;
}

static const char *getprogname(void)
{
	return progname;
}
#endif

#define SANE_PATH "/srv/git/bin:/srv/git/git-shell-commands:/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin"
#define STORE_META_REF "refs/info/rpi-self"

/* Variables worth carrying over from the caller's environment. */
static const char *const keep_exact[] = {
	"TERM", "COLORTERM", "TZ", "LANG", "LANGUAGE",
	"SSH_TTY", "SSH_CONNECTION", "SSH_CLIENT",
	NULL
};

static int keep_var(const char *name)
{
	for (const char *const *k = keep_exact; *k; k++)
		if (strcmp(name, *k) == 0)
			return 1;
	return strncmp(name, "LC_", 3) == 0;
}

static int in_group(gid_t gid)
{
	int n = getgroups(0, NULL);
	if (n < 0)
		return 0;
	gid_t *list = malloc((n + 1) * sizeof *list);
	if (!list)
		return 0;
	n = getgroups(n, list);
	int found = getgid() == gid;
	for (int i = 0; i < n && !found; i++)
		found = list[i] == gid;
	free(list);
	return found;
}

/* Copy the GECOS full name (up to the first comma) of the caller. */
static char *gecos_name(const struct passwd *pw)
{
	const char *g = pw->pw_gecos;
	if (!g || !*g || *g == ',')
		return strdup(pw->pw_name);
	size_t len = strcspn(g, ",");
	char *name = strndup(g, len);
	/* Name containing a '&' would, per passwd(5), expand to the login. */
	return name;
}

int main(int argc, char *argv[])
{
	setprogname(argv[0]);

	struct passwd *caller = getpwuid(getuid());
	if (!caller) {
		fprintf(stderr, "%s: unknown caller uid %u\n", getprogname(), getuid());
		return 1;
	}

	/*
	 * getpwuid() and getpwnam() share one static buffer on musl, so take
	 * what we need from the caller before looking up git.
	 */
	char *name = gecos_name(caller);

	struct passwd *git = getpwnam(GIT_USER);
	if (!git) {
		fprintf(stderr, "%s: no such user: %s\n", getprogname(), GIT_USER);
		return 1;
	}

	if (getuid() != 0 && !in_group(git->pw_gid)) {
		fprintf(stderr, "%s: you are not in group %s\n", getprogname(), GIT_USER);
		return 1;
	}

	/* Same for git's home: copy it out of the static passwd buffer. */
	char *home = strdup(git->pw_dir);
	if (!name || !home) {
		perror(getprogname());
		return 1;
	}

	/* Snapshot the variables to keep before wiping the environment. */
	struct { char *name, *value; } saved[32];
	size_t nsaved = 0;
	for (char **e = environ; e && *e && nsaved < sizeof saved / sizeof *saved; e++) {
		size_t len = strcspn(*e, "=");
		if (!(*e)[len])
			continue;
		char *n = strndup(*e, len);
		if (n && keep_var(n)) {
			saved[nsaved].name = n;
			saved[nsaved].value = strdup(*e + len + 1);
			nsaved++;
		} else {
			free(n);
		}
	}

	/*
	 * Become git: group first, while we still can.  Installed 6750 we
	 * are already git:git (effective), which is what lets setresgid()
	 * below succeed; the caller's supplementary groups stay, since
	 * setgroups()/initgroups() need root.  Run as root, do it properly.
	 */
	if ((geteuid() == 0 && initgroups(GIT_USER, git->pw_gid) != 0) ||
	    setresgid(git->pw_gid, git->pw_gid, git->pw_gid) != 0 ||
	    setresuid(git->pw_uid, git->pw_uid, git->pw_uid) != 0) {
		fprintf(stderr, "%s: cannot become %s: %s\n",
			getprogname(), GIT_USER, strerror(errno));
		return 1;
	}

	clearenv();
	for (size_t i = 0; i < nsaved; i++)
		setenv(saved[i].name, saved[i].value, 1);
	setenv("HOME", home, 1);
	setenv("USER", GIT_USER, 1);
	setenv("LOGNAME", GIT_USER, 1);
	setenv("SHELL", SHELL_PATH, 1);
	setenv("PATH", SANE_PATH, 1);
	setenv("GIT_AUTHOR_NAME", name, 1);
	setenv("GIT_COMMITTER_NAME", name, 1);
	setenv("STORE_META_REF", STORE_META_REF, 1);

	umask(022);

	if (argc > 1) {
		/* Stay in the caller's cwd if git can reach it, else go home. */
		if (access(".", X_OK) != 0 && chdir(home) != 0)
			chdir("/");
		execvp(argv[1], argv + 1);
		fprintf(stderr, "%s: %s: %s\n", getprogname(), argv[1], strerror(errno));
		return errno == ENOENT ? 127 : 126;
	}

	/* The interactive shell starts in git's home, wherever passwd says. */
	if (chdir(home) != 0)
		chdir("/");

	execl(SHELL_PATH, "ash", (char *)NULL);
	fprintf(stderr, "%s: %s: %s\n", getprogname(), SHELL_PATH, strerror(errno));
	return 126;
}
