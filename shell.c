#include "shell.h"
#define GIT_SHELL_USAGE _("usage: %s [-c CMD]\n")

int main(int argc, char **argv)
{
	char *one_cmd = NULL;
	int opt;
	while ((opt = getopt(argc, argv, "hc:")) != -1) {
		switch (opt) {
		case 'h':
			fprintf(stdout, GIT_SHELL_USAGE, argv[0]);
			return EXIT_SUCCESS;
		case 'c':
			if (one_cmd) {
				fprintf(stderr, _("%s: You may only supply -c once.\n"),
					argv[0]);
				return EXIT_FAILURE;
			}
			one_cmd = optarg;
			break;
		default: /* '?' */
			fprintf(stderr, GIT_SHELL_USAGE, argv[0]);
			return EXIT_FAILURE;
		}
	}

	if (optind < argc) {
		fprintf(stderr, _("%s: extra arguments following argument %d\n"),
			argv[0], optind);
		return EXIT_FAILURE;
	}

	fprintf(stderr, "one_cmd = %s\n", one_cmd);
	return EXIT_SUCCESS;
}
