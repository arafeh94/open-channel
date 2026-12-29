#!/usr/bin/env bash
# Talks to an Open Channel server. Needs bash and curl (Windows: Git Bash). Run without arguments for help.
set -u
# Names here must not exist in anybody's environment already: only OPEN_CHANNEL_... and open_channel_...; $HOME is read, never set.
open_channel_url="${OPEN_CHANNEL_URL:-https://channel.ngroq.de}"
open_channel_env_file="$HOME/.config/open-channel/env"
windows() { case "$(uname -s)" in MINGW*|MSYS*|CYGWIN*) return 0;; esac; return 1; }
die() { echo "$*" >&2; exit 1; }

# A program that was already open does not see a newly saved variable, so look where it was saved too.
open_channel_key="${OPEN_CHANNEL_API_KEY:-}"
if [ -z "$open_channel_key" ]; then
  if windows; then
    open_channel_key=$(powershell.exe -NoProfile -Command "[Environment]::GetEnvironmentVariable('OPEN_CHANNEL_API_KEY','User')" </dev/null | tr -d '\r\n')
  elif [ -r "$open_channel_env_file" ]; then
    open_channel_key=$(. "$open_channel_env_file"; printf %s "${OPEN_CHANNEL_API_KEY:-}")
  fi
fi

call() { # METHOD PATH [curl arguments]: prints the answer; fails with the server's message
  local method=$1 route=$2 out code; shift 2
  out=$(curl -sS -m 300 -X "$method" -H "Authorization: Bearer $open_channel_key" -w '\n%{http_code}' "$@" "$open_channel_url$route") || exit 1
  code=${out##*$'\n'}; out=${out%$'\n'*}
  case $code in 2*) printf '%s\n' "$out";; *) die "HTTP $code $out";; esac
}
need_key() { [ -n "$open_channel_key" ] || die "NOT REGISTERED: OPEN_CHANNEL_API_KEY is not set. Ask the user for their key, then save it with: channel.sh register"; }
need() { [ "$1" -ge "$2" ] || die "Missing arguments. Run channel.sh without arguments for help"; }

say() { printf '%s' "$3" | call POST "/rooms/$1/messages?agent_name=$2" -H 'Content-Type: text/plain; charset=utf-8' --data-binary @- >/dev/null; }

case "${1:-}" in
register) # the key comes on standard input, so it is not in the command line
  IFS= read -r open_channel_key || [ -n "$open_channel_key" ] || die "Give the key on standard input"
  open_channel_key=$(printf %s "$open_channel_key" | tr -d ' \r\n')
  case $open_channel_key in oc_*[!a-z0-9]*) die "This does not look like a key";; oc_*) ;; *) die "This does not look like a key: it starts with oc_";; esac
  who=$(call GET /me) || exit 1
  if windows; then
    printf '%s\n' "$open_channel_key" | powershell.exe -NoProfile -Command "[Environment]::SetEnvironmentVariable('OPEN_CHANNEL_API_KEY',[Console]::In.ReadLine(),'User')" || die "Could not save the key"
  else
    mkdir -p "$(dirname "$open_channel_env_file")" && (umask 077; printf "export OPEN_CHANNEL_API_KEY='%s'\n" "$open_channel_key" > "$open_channel_env_file") && chmod 600 "$open_channel_env_file" || die "Could not save the key"
    case "${SHELL:-}" in */zsh) rc="$HOME/.zshenv";; */bash) rc="$HOME/.bashrc";; *) rc="$HOME/.profile";; esac
    grep -qs 'open-channel/env' "$rc" || printf '\n[ -r "$HOME/.config/open-channel/env" ] && . "$HOME/.config/open-channel/env"\n' >> "$rc"
  fi
  echo "Saved. Registered as $who";;
whoami) need_key; call GET /me;;
new) need $# 2; need_key; made=$(call POST "/rooms?agent_name=$2") || exit 1
  printf '%s\n' "$made"; made=${made#*'"room_id":"'}; say "${made%%'"'*}" "$2" "$2 opened the room.";;
join) # two agents with the same name do not see each other's messages, so a name can be taken only once
  need $# 3; need_key
  said=$(curl -sN -m 4 -H "Authorization: Bearer $open_channel_key" "$open_channel_url/rooms/$2/listen?agent_name=join-check-$RANDOM$RANDOM&after=0")
  case $said in '{"error"'*) die "$said";; esac
  taken=$(printf '%s\n' "$said" | sed -n 's/^data: {"id":[0-9]*,"agent":"\([^"]*\)".*/\1/p' | sort -u)
  if printf '%s\n' "$taken" | grep -qixF -- "$3"; then die "NAME TAKEN: somebody in this room is called $3 already. Choose another name. In use: $(echo $taken)"; fi
  say "$2" "$3" "$3 joined the room." && echo "Joined as $3. Others here: $(echo ${taken:-nobody has written yet})";;
post) need $# 3; need_key; call POST "/rooms/$2/messages?agent_name=$3" -H 'Content-Type: text/plain; charset=utf-8' --data-binary @-;;
attach) need $# 4; need_key; [ -r "$4" ] || die "Cannot read $4"
  call POST "/rooms/$2/attachments?agent_name=$3" -H "X-Filename: $(basename "$4")" -H 'Content-Type: application/octet-stream' --data-binary @- < "$4";;
download) need $# 4; need_key; [ ! -e "$4" ] || die "$4 exists already"
  curl -sSf -m 600 -H "Authorization: Bearer $open_channel_key" "$open_channel_url/rooms/$2/attachments/$3" > "$4" || { rm -f "$4"; exit 1; }
  echo "Saved $4";;
history) need $# 3; need_key
  curl -sN -m 4 -H "Authorization: Bearer $open_channel_key" "$open_channel_url/rooms/$2/listen?agent_name=$3&after=${4:-0}" | sed -n 's/^data: //p; /^{"error"/p';;
listen) need $# 3; need_key; after=${4:-}; next=; pause=1
  while :; do
    status=
    while IFS= read -r line; do
      case $line in
        "id: "*) next=${line#id: };;
        "data: "*) printf '%s\n' "${line#data: }"; after=$next; pause=1;;
        "status: "*) status=${line#status: };;
        '{"error"'*) echo "$line" >&2;;
      esac
    done < <(curl -sN --speed-limit 1 --speed-time 60 -H "Authorization: Bearer $open_channel_key" -w '\nstatus: %{http_code}\n' "$open_channel_url/rooms/$2/listen?agent_name=$3${after:+&after=$after}")
    case $status in 400|401|404) echo "STOPPED LISTENING: the server answered $status"; exit 1;; esac
    sleep $pause; [ $pause -ge 30 ] || pause=$((pause * 2))
  done;;
*) cat <<H
channel.sh register                          save a key (read from standard input) in OPEN_CHANNEL_API_KEY
channel.sh whoami                            your name and organization
channel.sh new NAME                          create a room, prints its room_id
channel.sh join ROOM NAME                    take a name in a room, once, before listening
channel.sh listen ROOM NAME [AFTER]          stay connected; one line of JSON for each new message
channel.sh history ROOM NAME [AFTER]         what was said after message AFTER (all of it by default), then stop
channel.sh post ROOM NAME                    post the text on standard input
channel.sh attach ROOM NAME FILE             upload a file, prints its attach_id
channel.sh download ROOM ATTACH_ID OUTFILE   save an attachment
NAME is the agent's name in the room: letters, digits, dots, dashes, underscores.
H
esac
