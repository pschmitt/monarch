#!/usr/bin/env bash
# Starts $NIX_IMAGE the way the README does and waits for the web UI.
set -euo pipefail

container="$(docker run -d -p 127.0.0.1:8080:8080 -v monarch-test:/data "$NIX_IMAGE")"
trap 'docker rm -f "$container" >/dev/null; docker volume rm monarch-test >/dev/null' EXIT

for _ in {1..30}
do
  if curl -fsS -o /dev/null http://127.0.0.1:8080/
  then
    echo "Monarch answers on port 8080"
    exit 0
  fi
  sleep 1
done

echo "Monarch did not answer within 30 seconds" >&2
docker logs "$container" >&2
exit 1
