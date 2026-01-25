CFLAGS=	-Wall -Werror -Wpedantic
prog=	gauth shell any-shell
intl=	po/zh_CN.mo

all: ${prog} ${intl}

.c:
	${CC} ${CFLAGS} $< -o $@

shell.c: shell.h

po/zh_CN.mo: po/zh_CN.po
	./po.sh tr-make zh_CN

clean:
	rm -f ${prog}

.PHONY: all clean
