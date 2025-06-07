#include <dirent.h>
#include <errno.h>
#include <stdarg.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <sys/types.h>
#include <unistd.h>

#define MAX_USER_LENGTH 64

static void die (const char *words)
{
	fprintf (stderr, "%s", words);
	fflush (stderr);
	exit (1);
}

static void vdie (const char *format, ...)
{
	va_list ap;
	va_start (ap, format);
	vfprintf (stderr, format, ap);
	va_end (ap);
	fflush (stderr);
	exit (1);
}

void *xalloc (size_t size, size_t nelem)
{
	errno = 0;
	void *array = malloc(size * nelem);
	if (!array) {
		vdie ("memory error: %s", strerror(errno));
	}
	return array;
}

#define STRBUF_ALLOC 4096
static char STRBUF[STRBUF_ALLOC];

int main ()
{
	/* Ban empty strings in case path concatenation
	 * escapes to the root directory (/etc/actor). */
	char *HOME = getenv ("HOME");
	if (HOME == NULL || strlen(HOME) < 1) {
		die ("error: $HOME is unset\n");
	}
	/* Append "/etc/actor" at the end of "$HOME" */
	size_t actor_len = strlen(HOME) + 10;
	char *actor_dir = (char *) xalloc(sizeof(char), actor_len + 1);
	{
		char *actor_ptr = actor_dir;
		actor_ptr = stpcpy(actor_ptr, HOME);
		actor_ptr = stpcpy(actor_ptr, "/etc/actor");
	}

	DIR *actor_dp;
	/* ENOTDIR, EACCES, ... so many ways to die */
	if (!( actor_dp = opendir(actor_dir) )) {
		vdie ("error: $HOME/etc/actor: %s\n", strerror(errno));
	}

	struct dirent *child;
	char *child_path = (char *) xalloc(sizeof(char),
			actor_len + MAX_USER_LENGTH + 1);
	char *child_file;
	{
		char *child_ptr = stpcpy(child_path, actor_dir);
		*child_ptr++ = '/';
		child_file = child_ptr;
	}
	while (( child = readdir(actor_dp) )) {
		char *child_name = child->d_name;
		if (strcmp(".", child_name) == 0) {
			continue;
		}
		if (strcmp("..", child_name) == 0) {
			continue;
		}
		size_t child_len = strlen(child_name);
		if (child_len > MAX_USER_LENGTH) {
			vdie ("error: user name too long "
				"(%zu please, %zu is not ok)\n",
				MAX_USER_LENGTH, child_len);
		}
		strcpy (child_file, child_name);
		FILE *child_fp;
		if (!( child_fp = fopen (child_path, "r") )) {
			vdie ("error: open %s: %s\n", child_path, strerror(errno));
		}

		size_t lineno = 0;
		while (( fgets (STRBUF, STRBUF_ALLOC, child_fp) )) {
			++lineno;
			size_t strbuf_len = strlen(STRBUF);
			if (strbuf_len > STRBUF_ALLOC - 2) {
				fclose (child_fp);
				closedir (actor_dp);
				vdie ("error: read %s, line %zu: very "
					"long line\n", child_name, lineno);
			}
			/* Very long lines aren't fine even if we're
			 * reading comments.  (This is a BUG in some
			 * sense, but we have to play it safe.) */
			size_t visible_index = 0;
			for (; visible_index < strbuf_len; ++visible_index) {
				char my_char = STRBUF[visible_index];
				if (!( my_char == ' ' || my_char == '\t' )) {
					break;
				}
			}
			/* This skips indefinite whitespace lines */
			char first_visible = STRBUF[visible_index];
			if (visible_index == strbuf_len
				|| first_visible == '#'
				|| first_visible == '\n')
			{
				continue;
			}
			if (STRBUF[strbuf_len - 1] != '\n') {
				fclose (child_fp);
				closedir (actor_dp);
				vdie ("error: read %s, line %zu: "
					"unterminated line\n", child_name, lineno);
			}
			printf ("restrict,pty,"
				"command=\"./bin/git-shell\","
				"environment=\"GIT_SHELL_USER=");
			for (char *start = child_name; *start != '\0'; ++start) {
				if (*start == '"') {
					printf ("\\\"");
				}
				else {
					printf ("%c", *start);
				}
			}
			printf ("\" %s", STRBUF);
		}
		if ( ferror(child_fp) ) {
			fclose (child_fp);
			closedir (actor_dp);
			vdie ("error: read %s: %s\n", child_name, strerror(errno));
		}
		fclose (child_fp);
	}

	closedir (actor_dp);
	return 0;
}
