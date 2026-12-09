#!/bin/sh
# Cuts the pool's copy of shrink.bin (300001 bytes, the only file of that
# size) to 100000 bytes, in the running container `dcache`.
set -eu
docker exec -u 0 dcache sh -c '
  found=0
  for f in /pool/data/*; do
    if [ "$(wc -c < "$f")" -eq 300001 ]; then
      truncate -s 100000 "$f"
      found=$((found + 1))
    fi
  done
  [ "$found" -eq 1 ] || { echo "shrink.sh: $found copies of 300001 bytes in /pool/data" >&2; exit 1; }
'
