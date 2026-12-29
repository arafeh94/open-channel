#!/bin/bash
# Run once by the owner, in a real terminal:  ssh -t ocivm0 bash open-channel-deploy/setup-database.sh
# Asks for the HeatWave admin login, makes the open_channel database with its own login, and switches the server to it.
# The admin password is not kept anywhere.
set -euo pipefail
cd "$(dirname "$0")"
open_channel_host=10.0.1.218
if [ ! -s open-channel ]; then echo "The program is not here. Run deploy/deploy.sh first."; exit 1; fi
if ! sudo test -e /etc/open-channel/database && [ -n "$(open-channel key list 2>/dev/null)" ]; then
  echo "The old database already has keys in it. Nothing was changed: they have to be carried over first."; exit 1
fi
chmod +x open-channel # lost on the way from Windows
open_channel_address=
for _ in 1 2 3; do
  read -rp "HeatWave admin user: " open_channel_admin
  read -rsp "Password (not shown): " open_channel_password; echo
  if open_channel_address=$(printf '%s\n%s\n' "$open_channel_admin" "$open_channel_password" | ./open-channel database setup $open_channel_host); then break; fi
done
unset open_channel_password
[ -n "$open_channel_address" ] || exit 1
sudo install -d -m 750 -g open-channel /etc/open-channel
printf '%s\n' "$open_channel_address" | sudo sh -c 'umask 027; cat > /etc/open-channel/database; chgrp open-channel /etc/open-channel/database; chmod 640 /etc/open-channel/database'
bash setup.sh
open-channel key list && echo "Open Channel now uses HeatWave. You can close this window."
