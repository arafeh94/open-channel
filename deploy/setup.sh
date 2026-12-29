#!/bin/bash
# Runs on ocivm0, from the unpacked folder (deploy/deploy.sh sends it). Safe to run again: keys, rooms and files are kept.
set -euo pipefail
cd "$(dirname "$0")"
sudo test -s /etc/open-channel/database || { echo "No database login yet. The owner runs once: ssh -t ocivm0 bash open-channel-deploy/setup-database.sh"; exit 1; }
id open-channel >/dev/null 2>&1 || sudo useradd --system --no-create-home --shell /usr/sbin/nologin open-channel
sudo install -d -m 755 /opt/open-channel /etc/caddy/sites
sudo install -m 755 open-channel /opt/open-channel/open-channel
sudo install -m 755 open-channel-admin /usr/local/bin/open-channel
sudo install -m 644 open-channel.service /etc/systemd/system/open-channel.service
sudo systemctl daemon-reload; sudo systemctl enable -q open-channel; sudo systemctl restart open-channel
sudo install -m 644 open-channel.caddy /etc/caddy/sites/open-channel.caddy
grep -q '^import /etc/caddy/sites/' /etc/caddy/Caddyfile || echo "NOTE: the Caddyfile (project ngrol) does not import /etc/caddy/sites/*.caddy"
sudo -u caddy caddy validate --config /etc/caddy/Caddyfile --adapter caddyfile 2>&1 | tail -1
sudo systemctl reload caddy; sleep 1; systemctl is-active open-channel caddy
