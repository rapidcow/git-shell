#include <fcntl.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

static char STR_ENOUSR[] = "REMOTE_USER unset\n";

int main(void)
{
	char *user;
	size_t len;

	if (!( user = getenv("REMOTE_USER") )) {
		write(STDERR_FILENO, STR_ENOUSR, sizeof(STR_ENOUSR) - 1);
		exit(EXIT_FAILURE);
	}

	len = strlen(user);
	user[len] = '\n';
	write(STDOUT_FILENO, user, len + 1);

	exit(EXIT_SUCCESS);
}
