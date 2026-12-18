#!/bin/zsh
set -eu
cd "${0:A:h}"
server="${DROIDHUB_INSPECTOR_SERVER:-$HOME/Applications/DroidHub.app/Contents/Resources/tools/scrcpy-server}"
if [[ ! -f "$server" ]] || [[ "$(shasum -a 256 < "$server" | cut -d ' ' -f1)" != "764eb6f79811d5211fe9df341120882ba9994c7a61b897d7bf3fb662e53bc536" ]]; then
  echo "Нужен scrcpy-server 5.0.1 из DroidHub Desktop 1.0.60."
  exit 1
fi
export DROIDHUB_INSPECTOR_SERVER="$server"
exec "$PWD/USB.command"
