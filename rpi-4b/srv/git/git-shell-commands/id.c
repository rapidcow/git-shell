#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

#define HAZ_NAME 2
#define HAZ_MAIL 1
#define ID_USAGE "usage: %s [-hnF]\n"
#define EX_USAGE 127  /* Similar to Git */

int main(int argc, char *argv[])
{
	char *user;

	int flags = HAZ_MAIL;
	/* -n = name */
	/* -F = full */
	/* each one overrides another */
	int opt;
	while (( opt = getopt(argc, argv, "hnF") ) != -1) {
		switch (opt) {
		case 'h':
			printf(ID_USAGE, argv[0]);
			puts("\n"
			     "By default an email address is printed.  Either one of\n"
			     "these mutually exclusive flags can alter this behavior:\n"
			     "\n"
			     "-n = name\n"
			     "-F = name <email> (suitable for Git commits)\n"
			     );
			exit(EXIT_SUCCESS);
			break;
		case 'n':
			flags = HAZ_NAME;
			break;
		case 'F':
			flags = HAZ_NAME | HAZ_MAIL;
			break;
		default: /* '?' */
			fprintf(stderr, ID_USAGE, argv[0]);
			exit(EX_USAGE);
		} /* esac */
	}

	if (optind < argc) {
		fprintf(stderr, "`%s' does not take positional arguments\n", argv[0]);
		fprintf(stderr, ID_USAGE, argv[0]);
		exit(EX_USAGE);
	}

	char *envname;
	fprintf(stderr, "flag = %d\n", flags);
	if (flags & HAZ_NAME && flags & HAZ_MAIL) {
		envname = "REMOTE_USERNAME";
	}
	else if (flags & HAZ_NAME) {
		envname = "REMOTE_NAME";
	}
	else {
		envname = "REMOTE_USER";
	}

	if (!( user = getenv(envname) )) {
		fprintf(stderr, "%s unset\n", envname);
		exit(EXIT_FAILURE);
	}

	/* string returned by getenv() may not be write-able! */
	printf("%s\n", user);
	exit(EXIT_SUCCESS);
}
