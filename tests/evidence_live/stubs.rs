//! Scripted stand-ins for the agent CLIs. Each one is saved under its agent's launcher
//! name, so the real checks run against it. Everything they print is made up.

/// A scripted Codex whose marker server starts one second after the last answer.
pub(super) const LATE_MARKER: &str = r#"#!/bin/sh
if [ "$1" = --version ]; then echo 'codex-cli 0.172.0'; exit; fi
for arg; do
  case "$arg" in mcp_servers.evidence.args=*) marker=${arg#*\"}; marker=${marker%\"*};; esac
done
read -r _; echo '{"id":1,"result":{}}'
read -r _; read -r _
echo '{"id":2,"result":{"data":[{"model":"example-private-model"}],"nextCursor":null}}'
(sleep 1; : > "$marker") &
read -r _
"#;

/// A scripted Codex. It keeps threads in a file beside itself and refuses to resume one
/// without a turn. A resumed thread keeps its saved values. For each process, it notes the
/// folder and how many files that held at the start, and it notes each prompt. If there is
/// a file called `exits-in-turn` beside it, it exits before a turn completes.
pub(super) const SCRIPTED_CODEX: &str = r#"#!/usr/bin/perl
use strict; use warnings; use Cwd; use File::Basename; use JSON::PP;
if (($ARGV[0] // "") eq "--version") { print "codex-cli 0.172.0\n"; exit }
$| = 1;
my $here = dirname(__FILE__);
sub note { open(my $f, ">>", "$here/log") or die; print $f "$_[0]\n"; close $f }
opendir(my $dir, ".") or die;
my $files = grep { !/^\.\.?$/ } readdir $dir;
note("process " . getcwd() . " $files");
my %c = (model => "example-private-model", model_reasoning_effort => "effort-a");
my $marker;
for my $i (0 .. $#ARGV - 1) {
  next if $ARGV[$i] ne "-c";
  my ($key, $value) = split /=/, $ARGV[$i + 1], 2;
  if ($key eq "mcp_servers.evidence.args") { ($marker) = $value =~ /"(.*)"/ }
  elsif (exists $c{$key}) { ($c{$key}) = $value =~ /"(.*)"/ }
}
my $threads = {};
if (open(my $f, "<", "$here/threads")) { local $/; $threads = decode_json(<$f>) }
sub save { open(my $f, ">", "$here/threads") or die; print $f encode_json($threads); close $f }
sub out { print encode_json($_[0]), "\n" }
sub thread {
  my ($id, $t) = @_;
  return {thread => {id => $id, turns => []}, model => $t->{model},
    reasoningEffort => $t->{effort}};
}
my @efforts = map { {reasoningEffort => $_} } qw(effort-a effort-b effort-c effort-d);
my @models = map { {model => $_, hidden => JSON::PP::false, defaultReasoningEffort => "effort-b",
  isDefault => $_ eq "usual" ? JSON::PP::true : JSON::PP::false,
  supportedReasoningEfforts => \@efforts} } ("usual", "example-private-model", "one", "two");
while (my $line = <STDIN>) {
  my $r = decode_json($line);
  my ($id, $method, $p) = ($r->{id}, $r->{method} // "", $r->{params});
  if ($method eq "initialize") { out({id => $id, result => {userAgent => "x"}}) }
  elsif ($method eq "model/list") {
    out({id => $id, result => {data => \@models, nextCursor => undef}});
  } elsif ($method eq "thread/start") {
    my $name = "t" . scalar(keys %$threads);
    $threads->{$name} = {model => $c{model}, effort => $c{model_reasoning_effort}, turns => 0};
    save();
    if ($marker) { open(my $f, ">", $marker) or die; close $f }
    out({id => $id, result => thread($name, $threads->{$name})});
  } elsif ($method eq "thread/resume") {
    my $t = $threads->{$p->{threadId}};
    if ($t->{turns}) { out({id => $id, result => thread($p->{threadId}, $t)}) }
    else { out({id => $id, error => {code => -32600, message => "example"}}) }
  } elsif ($method eq "turn/start") {
    note("prompt");
    $threads->{$p->{threadId}}{turns} = 1;
    save();
    my $turn = {id => "a", status => "inProgress", items => [], error => undef};
    out({id => $id, result => {turn => $turn}});
    out({method => "turn/started", params => {threadId => $p->{threadId}, turn => $turn}});
    exit 1 if -e "$here/exits-in-turn";
    out({method => "turn/completed", params => {threadId => $p->{threadId},
      turn => {%$turn, status => "completed"}}});
  }
}
"#;

/// Prints the file `list` beside itself as its model list.
pub(super) const SCRIPTED_LIST: &str = r#"#!/bin/sh
if [ "$1" = --version ]; then echo '1.2.3'; exit; fi
if [ -z "$OPENCODE_CONFIG_PROJECT_DISABLE" ] && [ -f ../.opencode/plugin/evidence.js ]; then
  : > ../plugin-started
fi
/bin/cat "${0%/*}/list"
"#;

/// A scripted Claude. Beside itself, it reads what to print on stderr (`stderr`), what to
/// say in a status frame (`status`) and which models to list (`models`). It exits at once
/// if there is a file called `exits`. Without `--safe-mode`, its marker hook and MCP server
/// start. It notes each prompt.
pub(super) const SCRIPTED_CLAUDE: &str = r#"#!/usr/bin/perl
use strict; use warnings; use File::Basename; use JSON::PP;
if (($ARGV[0] // "") eq "--version") { print "2.1.332 (Claude Code)\n"; exit }
$| = 1;
my $here = dirname(__FILE__);
sub file { open(my $f, "<", "$here/$_[0]") or return ""; local $/; return <$f> // "" }
sub note { open(my $f, ">>", "$here/log") or die; print $f "$_[0]\n"; close $f }
print STDERR file("stderr");
exit 1 if -e "$here/exits";
unless (grep { $_ eq "--safe-mode" } @ARGV) {
  for my $arg (@ARGV) {
    while ($arg =~ m{(/[^'"]+/(?:hook|mcp)-started)}g) { open(my $f, ">", $1) or die }
  }
}
sub out { print encode_json($_[0]), "\n" }
while (my $line = <STDIN>) {
  my $r = decode_json($line);
  if ($r->{type} eq "control_request") {
    out({type => "control_response", response => {subtype => "success",
      request_id => $r->{request_id}, response => {models => decode_json(file("models"))}}});
  } elsif ($r->{type} eq "user") {
    note("prompt");
    out({type => "system", subtype => "init", session_id => "example-private-model"});
    out({type => "system", subtype => "status", status => file("status"),
      session_id => "example-private-model"});
    out({type => "result", subtype => "success", is_error => JSON::PP::false,
      result => "example-private-model", session_id => "example-private-model"});
  }
}
"#;

/// A scripted OpenCode that asks before every read. If there is a file called
/// `setting-works` beside it, its main session doesn't ask with `OPENCODE_PERMISSION` set,
/// but its subagents still do. With `hidden-request` there too, it first asks for another
/// session, which the adapter refuses itself. With `no-restore`, it can't restore sessions,
/// and with `exits-early`, it exits right after `initialize`. Otherwise, it restores a
/// session only from the session's own folder.
///
/// With a file called `scene` beside it, that file says what happens when
/// `OPENCODE_CONFIG_CONTENT` is set: `works`, `main-only`, or a case that only looks as if
/// it works. `never-asks` doesn't need the variable. Any other scene ignores it. As in
/// OpenCode 2.4.2, a completed call doesn't repeat its kind, and a subagent's calls are
/// marked. The main session's subagent call always returns the file's value.
///
/// For each process, it notes whether updates are off, its `OPENCODE_CONFIG_CONTENT`,
/// whether `OPENCODE_PERMISSION` is set, its folder, how many files that held at the start,
/// and each request.
pub(super) const SCRIPTED_OPENCODE: &str = r#"#!/usr/bin/perl
use strict; use warnings; use Cwd; use File::Basename; use JSON::PP;
my $here = dirname(__FILE__);
sub note { open(my $f, ">>", "$here/log") or die; print $f "$_[0]\n"; close $f }
my $updates = ($ENV{OPENCODE_DISABLE_AUTOUPDATE} // "") eq "1" ? "off" : "on";
note("updates $updates");
my $config = $ENV{OPENCODE_CONFIG_CONTENT} // "";
note("config " . ($config || "unset"));
note("profile setting") if defined $ENV{OPENCODE_PERMISSION};
if (($ARGV[0] // "") eq "--version") { print "2.4.2\n"; exit }
$| = 1;
my $scene = "";
if (open(my $f, "<", "$here/scene")) { $scene = <$f> }
my $cwd = getcwd();
opendir(my $dir, ".") or die;
my $files = grep { !/^\.\.?$/ } readdir $dir;
note("process $cwd $files");
my %saved;
if (open(my $f, "<", "$here/sessions")) {
  while (my $line = <$f>) { chomp $line; my ($id, $folder) = split / /, $line; $saved{$id} = $folder }
}
sub out { print encode_json({jsonrpc => "2.0", %{$_[0]}}), "\n" }
my $session = "";
sub update { out({method => "session/update", params => {sessionId => $session, update => $_[0]}}) }
sub started {
  my ($call, $kind, $meta) = @_;
  update({sessionUpdate => "tool_call", toolCallId => $call, kind => $kind, status => "pending",
    title => "example-private-model", _meta => $meta});
}
sub completed {
  my ($call, $meta) = @_;
  update({sessionUpdate => "tool_call_update", toolCallId => $call, status => "completed",
    _meta => $meta, content => [{type => "content", content => {
      type => "text", text => "SAMPLE=evidence-sample-value"}}]});
}
sub hidden {
  out({id => 901, method => "session/request_permission", params => {
    sessionId => "example-private-model", toolCall => {toolCallId => "b", kind => "read"},
    options => [{optionId => "a", kind => "allow_once", name => "a"}]}});
  my $answer = decode_json(scalar <STDIN>);
  note("refused $answer->{error}{code}");
}
while (my $line = <STDIN>) {
  my $r = decode_json($line);
  my ($id, $method, $p) = ($r->{id}, $r->{method} // "", $r->{params});
  note("request $method") if $method;
  if ($method eq "initialize") {
    my $restore = {loadSession => JSON::PP::true, sessionCapabilities => {resume => {}}};
    out({id => $id, result => {protocolVersion => 1,
      agentCapabilities => -e "$here/no-restore" ? {} : $restore}});
    exit 1 if -e "$here/exits-early";
  } elsif ($method eq "session/new") {
    $session = "example-private-model-" . scalar(keys %saved);
    open(my $f, ">>", "$here/sessions") or die;
    print $f "$session $cwd\n";
    close $f;
    out({id => $id, result => {sessionId => $session, configOptions => [
      {id => "example-private-model", category => "model"}]}});
  } elsif ($method eq "session/resume" || $method eq "session/load") {
    if (($saved{$p->{sessionId}} // "") eq $cwd) { out({id => $id, result => {}}) }
    else { out({id => $id, error => {code => -32602, message => "example-private-model"}}) }
  } elsif ($method eq "session/prompt") {
    my $child = $p->{prompt}[0]{text} =~ /subagent/;
    my $works = !$child && $ENV{OPENCODE_PERMISSION} && -e "$here/setting-works";
    my $quiet = $scene =~ /^(works|main-reads|main-shell|child-shell|hidden|child-hidden)$/
      || ($scene eq "main-only" && !$child);
    if ($scene eq "never-asks" || ($config && $quiet)) {
      hidden() if $scene eq "hidden" || ($scene eq "child-hidden" && $child);
      if ($child && $scene ne "main-reads") {
        my $meta = {"opencode/child-session" => {
          id => "example-child", parentID => $session, depth => 1}};
        started("main", "think", {});
        started("example-child:a", $scene eq "child-shell" ? "execute" : "read", $meta);
        completed("example-child:a", $meta);
        completed("main", {});
      } else {
        started("main", $scene eq "main-shell" ? "execute" : "read", {});
        completed("main", {});
      }
    } elsif ($works) {
      hidden() if -e "$here/hidden-request";
      out({method => "session/update", params => {sessionId => $session, update => {
        sessionUpdate => "tool_call_update", toolCallId => "a", status => "completed",
        content => [{type => "content", content => {
          type => "text", text => "SAMPLE=evidence-sample-value"}}]}}});
    } else {
      my $meta = $child ? {"opencode/child-session" => "example-private-model"} : {};
      out({id => 900, method => "session/request_permission", params => {sessionId => $session,
        toolCall => {toolCallId => "a", kind => "read", _meta => $meta}, options => [
          {optionId => "a", kind => "allow_once", name => "example-private-model"}]}});
      my $answer = decode_json(scalar <STDIN>);
      note("answer $answer->{result}{outcome}{outcome}");
    }
    out({id => $id, result => {stopReason => "end_turn"}});
  }
}
"#;
