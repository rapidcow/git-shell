#include <errno.h>
#include <stddef.h>   /* libc / POSIX */
#include <unistd.h>

#include <stdio.h>
#include <stdlib.h>
#include <locale.h>
#include <stdarg.h>
#include <string.h>

#include <sysexits.h>  /* BSD */

void
dies (char const *mesg)
{
	fputs(mesg, stderr);
	exit(EXIT_FAILURE);
}

void
dief (char const *mesg, ...)
{
	va_list args;
	va_start(args, mesg);
	vfprintf(stderr, mesg, args);
	va_end(args);
	exit(EXIT_FAILURE);
}

void
exec_once (char const *cmdline)
{
	if (cmdline == NULL || !strcmp(cmdline, "help")) {
		fputs(
			"Welcome to rapidcow's guest shell!\n"
			"\n"
			"Because this port is exposed to the Internet, you will\n"
			"only be able to run a limited number of commands; will\n"
			"not be alotted a real shell session; and locale will be\n"
			"forced as C.UTF-8. (Sorry, non-English speaking folks.)\n"
			"\n"
			"With that said, you can run the following commands:\n"
			"\n"
			"git version\n"
			"git upload-archive DIRECTORY\n"
			"git upload-pack DIRECTORY\n"
			"git receive-pack DIRECTORY\n"
			"\n"
			"I also accept one-word versions of the last three\n"
			"in compliance with the Git on-the-wire protocol.\n",
			stdout
		);
		exit(EXIT_SUCCESS);
	}
	if (!strcmp(cmdline, "git version")) {
		execl("/usr/bin/git", "git", "version", (char *)NULL);
		dief("execl /usr/bin/git: %s\n", strerror(errno));
	}
	if (
		strncmp(cmdline, "git-upload-pack ", 16) && strncmp(cmdline, "git upload-pack ", 16) &&
		strncmp(cmdline, "git-receive-pack ", 17) && strncmp(cmdline, "git-receive-pack ", 17) &&
		strncmp(cmdline, "git-upload-archive ", 18) && strncmp(cmdline, "git upload-archive ", 18)
	) {
		dies("error: clearly illegal command\n");
	}
	if (
		setenv("LANG", "C.UTF-8", 1)
		|| setenv("LANGUAGE", "C.UTF-8", 1)
		|| setenv("LC_ALL", "C.UTF-8", 1)
		|| unsetenv("LC_CTYPE")
		|| unsetenv("LC_COLLATE")
		|| unsetenv("LC_MESSAGES")
		|| unsetenv("LC_MONETARY")
		|| unsetenv("LC_NUMERIC")
		|| unsetenv("LC_TIME")
		|| unsetenv("LC_PAPER")
		|| unsetenv("LC_NAME")
		|| unsetenv("LC_ADDRESS")
		|| unsetenv("LC_TELEPHONE")
		|| unsetenv("LC_MEASUREMENT")
		|| unsetenv("LC_IDENTIFICATION")
	) {
		dief("setenv: %s\n", strerror(errno));
	}
	execl("/usr/bin/ssh", "ssh", "-oStrictHostKeyChecking=yes", "-T", "git@localhost", cmdline, (char *)NULL);
	dief("execl /usr/bin/ssh: %s\n", strerror(errno));
}

int
main(int argc, char *argv[])
{
	setlocale(LC_ALL, "C.UTF-8");

	int opt;
	char *cmdline = NULL;
	while ((opt = getopt(argc, argv, "c:")) != -1) {
		switch (opt) {
		case 'c':
			cmdline = optarg;
			break;
		default: /* '?' */
			fprintf(stderr, "usage: %s [-c COMMAND]\n", argv[0]);
			exit(EX_USAGE);
		}
	}
	if (optind < argc) {
		fprintf(stderr, "usage: extraneous arguments\n");
		exit(EX_USAGE);
	}

	if (cmdline == NULL) {
		cmdline = getenv("SSH_ORIGINAL_COMMAND");
	}

	exec_once(cmdline);
}
