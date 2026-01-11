#!/bin/sh

src='shell.c'

die () {
	printf '%s\n' "$*" >&2
	exit 1
}

test $# -ge 1 || die "usage: $0 [extract|tr-init|tr-sync|tr-make]"

case "$1" in
extract)
	set -x
	xgettext --language=C --keyword=_ --flag=_:1:pass-c-format --force-po -opo/messages.pot $src
	;;
tr-init)
	test $# -ge 2 || die "usage: $0 tr-init LANG"
	test -f po/messages.pot || die "error: you need to run \`$0 extract' first."
	set -x
	msginit --locale=$2.UTF-8 -opo/$2.po -ipo/messages.pot
	;;
tr-sync)
	test $# -ge 2 || die "usage: $0 tr-sync LANG"
	test -f po/messages.pot || die "error: you need to run \`$0 extract' first."
	set -x
	msgmerge --update po/$2.po po/messages.pot
	;;
tr-make)
	test $# -ge 2 || die "usage: $0 tr-make LANG"
	set -x
	msgfmt --check -opo/$2.mo po/$2.po
esac
