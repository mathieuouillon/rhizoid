#!/bin/bash
# Waits for the dCache of the `dcache` CI job (README.md) to take files,
# then puts the test files in /data through its WebDAV door, and waits for
# the dcap, GSI dcap and xrootd doors. Run from the workspace's root.
set -eu
data=crates/rhizoid-io/tests/data
webdav=http://localhost:8080/data

# The WebDAV door is up and a pool takes files: a first upload succeeds.
printf 'ready\n' > /tmp/ready.txt
tries=0
running() {
  if [ "$(docker inspect -f '{{.State.Running}}' dcache)" != true ]; then
    echo "seed.sh: the dcache container stopped" >&2
    exit 1
  fi
}
until running && curl --silent --show-error --fail --connect-timeout 5 --max-time 60 -T /tmp/ready.txt "$webdav/ready.txt"; do
  tries=$((tries + 1))
  if [ "$tries" -ge 60 ]; then
    echo "seed.sh: dCache took no file through WebDAV in 5 minutes" >&2
    exit 1
  fi
  sleep 5
done

for f in uproot_trees.root uproot_hists.root uproot_rntuple.root root_tree.root; do
  curl --silent --show-error --fail --connect-timeout 5 --max-time 60 -T "$data/$f" "$webdav/$f"
done
# A name the client sends percent-encoded.
curl --silent --show-error --fail --connect-timeout 5 --max-time 60 -T "$data/uproot_trees.root" "$webdav/my%20run%20%231.root"
# A file of a size no other has, for shrink.sh to find.
head -c 300001 /dev/urandom > /tmp/shrink.bin
curl --silent --show-error --fail --connect-timeout 5 --max-time 60 -T /tmp/shrink.bin "$webdav/shrink.bin"

# The doors: dcap, GSI dcap, xrootd.
for port in 22125 22128 1094; do
  tries=0
  until running && (exec 3<>/dev/tcp/localhost/$port) 2>/dev/null; do
    tries=$((tries + 1))
    if [ "$tries" -ge 60 ]; then
      echo "seed.sh: no door took a connection on port $port in 5 minutes" >&2
      exit 1
    fi
    sleep 5
  done
done
echo "seed.sh: dCache holds the test files"
