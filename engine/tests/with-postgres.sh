#!/bin/sh
# Runs a command with a throwaway Postgres next to it, for the tests that need one. Its address is in GREMLIN_TEST_DB.
# If you've set that yourself, the tests use your server and make databases of their own there.
set -eu

image=${POSTGRES_IMAGE:-postgres:17}
if [ -n "${GREMLIN_TEST_DB:-}" ]; then
    exec "$@"
fi
why=
if ! docker info >/dev/null 2>&1; then
    why="Docker isn't running here."
elif ! docker image inspect "$image" >/dev/null 2>&1; then
    why="Docker doesn't have $image yet. Get it with: docker pull $image"
fi
if [ -n "$why" ]; then
    echo "The tests that need Postgres are skipped. $why" >&2
    exec "$@"
fi

password=$(od -An -N16 -tx1 /dev/urandom | tr -d ' \n')
# Only this computer can reach it, and it's gone when it stops. So it doesn't have to wait for the disk, and that makes
# the attacks ten times as fast: each of them throws a whole database away.
box=$(POSTGRES_PASSWORD=$password docker run --rm --detach --pull=never --publish 127.0.0.1::5432 --env POSTGRES_PASSWORD "$image" \
    -c fsync=off -c max_connections=300)
trap 'docker stop --time 1 "$box" >/dev/null 2>&1 || true' EXIT
trap 'exit 130' INT
trap 'exit 143' TERM HUP

port=$(docker port "$box" 5432/tcp | head -n 1 | sed 's/.*://')
tries=0
# While it sets itself up, it doesn't listen on the network yet.
until docker exec "$box" pg_isready --quiet --host 127.0.0.1 --username postgres; do
    tries=$((tries + 1))
    if [ "$tries" -gt 60 ]; then
        echo "The throwaway Postgres didn't start:" >&2
        docker logs "$box" >&2
        exit 1
    fi
    sleep 0.5
done
GREMLIN_TEST_DB="postgresql://postgres:$password@127.0.0.1:$port/postgres" "$@"
