package IPC::Unix;

=head1 NAME

IPC::Unix - simple Unix IPC

=head1 SYNOPSIS

See B<utils/prep-commit> (previously known as
B<hooks/prepare-commit-msg>).

=head1 DESCRIPTION

This is a dumbed-down version of L<IPC::Run>, which is
used by L<Git::Repository::Command> (though only for
C<^O eq MSWin32> for some reason?)  It's not intended
to be any more than common code used by my scripts
that want to talk to Git bidirectionally.

Standard error is let loose, because why wouldn't they?
A good Unix program doesn't whine to stderr unless it
really needs your attention.  And I want errors to be
reported to me as soon as possible, so just let the
goddamn child inherit my stderr!

And no, I do not want to use C<Git.pm>... I can't
remember the arguments to C<command_bidi_pipe>.
And I don't like storing fancy states that are
anything more than a PID and the input/output handles.

=head1 BUGS

The design is awful and there is zero encapsulation.

You may think this is an object-oriented thing, but
in reality, it's just a hash that happens to always
be passed as the first argument.  Most of the time
it's really up to decide whether to call C<IPC::Unix::ok>
or C<< ->ok >>.

=cut

use strict;
use warnings;

use Carp qw(croak carp);
use Config qw(%Config);
use Fcntl qw( F_GETFD F_SETFD FD_CLOEXEC );
use Symbol ();

sub maybe_array
{
	my $ref = shift;
	UNIVERSAL::isa($ref, 'ARRAY') ?
	$ref : defined $ref ? [$ref] : [];
}

sub new
{
	my $class = shift;
	my %self = @_;
	defined $self{'exe'} or exists $self{'exe'} or croak
		"usage: $class->new( exe => 'git', ... )";
	bless \%self, $class;
}

# CAN I HAS STDERR???
sub has { my ($me, $hate) = @_;  grep $hate eq $_, @{$me->{'plz'}} }
# o noes stdout....
sub noes { my ($me, $want) = @_;  grep $want eq $_, @{$me->{'no'}} }

# This is basically the 'init' code IPC::Run calls.
# Only to be run by the child, since damages done
# would be global and would be extremely painful
# for the parent to restore.
sub init
{
	my $chld = shift;
	if (my $dir = maybe_array($chld->{'cwd'})) {
		# chdir is one of those functions whose empty
		# argument form actually does the same as cd
		# without an argument wtf ToT
		chdir $_ or die "$!\n" foreach @$dir;
	}
	delete $ENV{'TERM'};  # a dumb terminal
	if (defined (my $env = $chld->{'env'})) {
		foreach (keys %$env) {
			my $value = $env->{$_};
			if (defined $value) {
				$ENV{$_} = $value;
			} else {
				delete $ENV{$_};
			}
		}
	}
}

# Open a bidirectional pipe.  Stolen from System::Command
# (which in turn is inspired from IPC::Open3 and Sys::Cmd)
sub pipe
{
	my $self = shift;
	my $exe = $self->{'exe'};
	my %prop = %$self;
	while (@_ && UNIVERSAL::isa($_[$#_], 'HASH')) {
		my $soda = pop;
		while (my ($k, $v) = each %{ $soda }) {
			$prop{$k} = $v;
		}
	}
	my $chld = bless \%prop, ref($self);
	my @cmd = @_;

	# WANTED slightly misspelled
	my @WANTFD = (
		!$chld->noes('STDIN'),   # [0]
		!$chld->noes('STDOUT'),  # [1]
		!!$chld->has('STDERR'),  # [2]
	);

	#
	#    parent        child
	#     (us)         (git)
	#
	#     $in    -->    $IN
	#     $out   <--   $OUT
	#     $err   <--   $ERR
	#
	# All named from the Child's perspective...
	#
	my $in  = $WANTFD[0] ? Symbol::gensym : 0;
	my $out = $WANTFD[1] ? Symbol::gensym : 0;
	my $err = $WANTFD[2] ? Symbol::gensym : 0;
	my $IN  = $WANTFD[0] ? Symbol::gensym : 0;
	my $OUT = $WANTFD[1] ? Symbol::gensym : 0;
	my $ERR = $WANTFD[2] ? Symbol::gensym : 0;
	my $kid;

	# autoflush sources (write handles)
	select( ( select($in), $| = 1 )[0] )   if $WANTFD[0];
	select( ( select($OUT), $| = 1 )[0] )  if $WANTFD[1];
	select( ( select($ERR), $| = 1 )[0] )  if $WANTFD[2];

	# connect parent and child with pipes
	pipe $IN,  $in  or croak "input pipe: $!"  if $WANTFD[0];
	pipe $out, $OUT or croak "output pipe: $!" if $WANTFD[1];
	pipe $err, $ERR or croak "error pipe: $!"  if $WANTFD[2];

	# an extra pipe to communicate exec() failure
	pipe my ( $stat_r, $stat_w );

	# a fork in the road
	$kid = fork;
	croak "Can't fork: $!" unless defined $kid;

	if ($kid) {
		# We're the parent
		close $stat_w;
		close $IN   if $WANTFD[0];
		close $OUT  if $WANTFD[1];
		close $ERR  if $WANTFD[2];

		my $mesg = do { local $/; <$stat_r> };
		if (defined $mesg) {
			chomp $mesg;
			croak $mesg if $mesg;
		}
		close $stat_r;
	}
	else {
		# We're the child
		close $stat_r;
		close $in   if $WANTFD[0];
		close $out  if $WANTFD[1];
		close $err  if $WANTFD[2];

		eval {
			# close $stat_w on exec with FD_CLOEXEC
			my $flags = fcntl( $stat_w, F_GETFD, 0 )
				or die "fcntl GETFD failed: $!\n";
			fcntl( $stat_w, F_SETFD, $flags | FD_CLOEXEC )
				or die "fcntl SETFD failed: $!\n";

			# associate STDIN, STDOUT, STDERR to the pipes
			$WANTFD[0] and (open STDIN, "<&", $IN or die
				"Can't dup my IN ", fileno(STDIN),
				" from parent's IN ", fileno($IN),
				": $!\n",
			);

			$WANTFD[1] and (open STDOUT, ">&", $OUT or die
				"Can't dup my OUT ", fileno(STDOUT),
				" from parent's OUT ", fileno($OUT),
				": $!\n",
			);

			$WANTFD[2] and (open STDERR, ">&", $ERR or die
				"Can't dup my ERR ", fileno(STDERR),
				" from parent's ERR ", fileno($ERR),
				": $!\n",
			);

			$chld->init;

			# and finally, exec into @cmd
			exec($exe, @cmd) or die "Can't exec $exe: $!";
		};

		# exec never returns; something went wrong
		print $stat_w $@;
		close $stat_w;

		# DIE DIE DIE
		eval { require POSIX; POSIX::_exit(255) };
		exit 255;
	}

	$chld->{'cmd'} = \@cmd;
	$chld->{'pid'} = $kid;
	$chld->{'stdin'} = $in  if $WANTFD[0];
	$chld->{'stdout'} = $out if $WANTFD[1];
	$chld->{'stderr'} = $err if $WANTFD[2];
	$chld;
}

sub run
{
	my $self = shift;
	my $chld = $self->pipe(@_, { no => [qw(STDIN STDOUT)] });
	return $chld;
}

sub call
{
	my $self = shift;
	my $chld = $self->pipe(@_);
	return $chld;
}

sub reap
{
	my $chld = shift;
	my $pid = $chld->{'pid'};
	foreach my $name (qw( stdin stdout stderr )) {
		my $mouth = $chld->{$name};
		if (defined $mouth && $mouth->opened) {
			$mouth->close or
			carp "error closing kid ${pid}'s $name: $!";
		}
	}

	# Reap child (from System::Command::Reaper this time)
	my $kid = waitpid($pid, 0);
	if ($kid != $pid) {
		warn $kid == -1
		? "The reaper has missed your child $kid: $!"
		# POSIX!!! please don't do this to me....
		: "The reaper went after $kid not $pid??? $!";
		wantarray ? ( -1, -1, -1 ) : -1;
	}
	else {
		wantarray ? ( $? >> 8, $? & 127, $? & 128 ) : $?;
	}
}

BEGIN {
	no warnings 'once';
	*open = *pipe;
	*exit = *close = *reap;
}

sub ok
{
	my $chld = shift;
	my $croak = shift;
	my @remains = reap($chld);
	my $judgment = judge($chld, @remains);
	if ($judgment) {
		defined $croak or $croak = \&Carp::confess;
		$croak->($judgment);
	}
	return 1;
}

sub judge
{
	my $chld = shift;
	my ($exit, $sign, $core) = @_ ? @_ : reap($chld);
	return unless $exit || $sign || $core;

	my $die = shift;

	local $" = '';
	# Options taken from System::Command's $do_trace...
	my $stringify = sub {
		require Data::Dumper;
		Data::Dumper
			->new( \@_ )
			->Indent    (0)
			->Purity    (0)
			->Maxdepth  (0)
			->Quotekeys (0)
			->Sortkeys  (1)
			->Useqq     (1)
			->Terse     (1)
			->Dump      ()
		;
	};
	my @extraz = (" pid=$chld->{pid}");
	if (exists $chld->{cwd}) {
		push @extraz, ' [cwd=', join(', ',
			map { $stringify->($_) }
			@{maybe_array($chld->{cwd})}
		), ']';
	}
	if (exists $chld->{env}) {
		push @extraz, ' [env=', $stringify->($chld->{env}), ']';
	}
	# These are simple option names, there is no excuse for being long
	foreach my $cat (qw(no plz)) {
		if (my $ref = maybe_array($chld->{$cat})) {
			push @extraz, " [$cat=", join(' ',
				@$ref
			), ']' if @$ref;
		}
	}
	my $args = join ' ', $stringify->(
		$chld->{exe}, @{$chld->{cmd}},
	);
	my $sigm = '';
	if ($sign && $sign != -1) {
	# Convert signal number to signal string (if possible)
	my @sig_name = split / /, $Config{'sig_name'};
	my $sigs = $sig_name[$sign];
		$sigm = $sigs ? ", SIG$sigs" : ", signal $sign";
	}
	"$args@extraz died of code $exit$sigm" . (" core dumped") x!! $core;
}

1;
