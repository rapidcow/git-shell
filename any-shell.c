#include <stddef.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

void
exec_once (char const *cmdline)
{
	fprintf(stderr, "Run: \"%s\"\n", cmdline);
	exit(EXIT_SUCCESS);
}

int
main(int argc, char *argv[])
{
	int opt;
	char *cmdline = NULL;
	while ((opt = getopt(argc, argv, "c:")) != -1) {
		switch (opt) {
		case 'c':
			cmdline = optarg;
			break;
		default: /* '?' */
			fprintf(stderr, "usage: %s [-c COMMAND]\n", argv[0]);
			exit(EXIT_FAILURE);
		}
	}
	if (optind < argc) {
		fprintf(stderr, "usage: extraneous arguments\n");
		exit(EXIT_FAILURE);
	}

	if (cmdline == NULL) {
		cmdline = getenv("SSH_ORIGINAL_COMMAND");
	}

	exec_once(cmdline);
}
