#!/usr/bin/env bash
set -euo pipefail

if [[ $# != 1 || ! -s "$1" ]]; then
  echo 'usage: update-server-feed.sh path/to/generated/servers.json' >&2
  exit 2
fi

feed_ref=refs/heads/server-list
blob=$(git hash-object -w -- "$1")
tree=$(printf '100644 blob %s\tservers.json\n' "$blob" | git mktree)
remote_listing=$(git ls-remote --refs origin "$feed_ref")
parent=()
if [[ -n "$remote_listing" ]]; then
  git fetch --no-tags origin "$feed_ref"
  previous=$(git rev-parse FETCH_HEAD)
  if [[ $(git rev-parse "$previous^{tree}") == "$tree" ]]; then
    echo 'The server feed is current.'
    exit 0
  fi
  parent=(-p "$previous")
fi

commit=$(git commit-tree "$tree" "${parent[@]}" -m 'Refresh Larp Online server list')
git push origin "$commit:$feed_ref"
