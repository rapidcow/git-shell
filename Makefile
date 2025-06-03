CFLAGS=	-Wall -Werror -Wpedantic
prog=	gauth

all: ${prog}

.c:
	${CC} ${CFLAGS} $< -o $@

clean:
	rm -f ${prog}

.PHONY: all clean
