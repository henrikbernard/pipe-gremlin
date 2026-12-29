#!/bin/sh
# Tries a download the way someone would who never saw Gremlin before: install it, open the example, and fix it.
#
#     download/try.sh <folder with everything that pack.mjs made>
set -eu

downloads=$(cd "$1" && pwd)
place=$(mktemp -d)
world=
# shellcheck disable=SC2329
clean() {
    [ -z "$world" ] || kill "$world" 2>/dev/null || true
    rm -rf "$place"
}
trap clean EXIT
trap 'exit 130' INT
trap 'exit 143' TERM HUP

wrong() {
    echo "✗ $*" >&2
    exit 1
}

echo "• Install it, and once more over itself, because that's how you get a newer one"
GREMLIN_FROM=$downloads GREMLIN_TO=$place/bin sh "$downloads/install.sh"
GREMLIN_FROM=$downloads GREMLIN_TO=$place/bin sh "$downloads/install.sh" >/dev/null
[ "$(ls -A "$place/bin")" = gremlin ] || wrong "The installer left something behind: $(ls -A "$place/bin")"
PATH=$place/bin:$PATH
cd "$place"

echo "• Open the example"
gremlin example --no-browser --port 0 >said 2>&1 &
world=$!
tries=0
until grep -q '/#key=' said; do
    tries=$((tries + 1))
    kill -0 "$world" 2>/dev/null && [ "$tries" -le 60 ] || wrong "The world didn't open: $(cat said)"
    sleep 0.5
done
address=$(sed -n 's|^ *\(http://[^/]*\)/#key=.*|\1|p' said)
key=$(sed -n 's|.*/#key=||p' said)
if command -v curl >/dev/null 2>&1; then
    curl -fsS "$address/" >page
    script=$(sed -n 's|.*src="\(/assets/[^"]*\.js\)".*|\1|p' page)
    [ -n "$script" ] || wrong "The world isn't in the program: $(cat page)"
    [ "$(curl -fsS "$address$script" | wc -c)" -gt 100000 ] || wrong "The world is only a part of what it should be."
    curl -fsS -H "Authorization: Bearer $key" "$address/api/code?node=model.station_visits" | grep -q trips || wrong "It doesn't show the code."
else
    echo "  There's no curl here, so nobody looked at the page."
fi
kill "$world"
wait "$world" || wrong "It didn't close the way it should: $(cat said)"
world=

echo "• Find the mistake"
code=0
gremlin run harbour-bikes >said 2>&1 || code=$?
if [ "$code" != 1 ] || ! grep -q 'found 51 bad rows' said; then
    wrong "The mistake wasn't found (code $code): $(cat said)"
fi
gremlin fix harbour-bikes >said 2>&1 || wrong "It can't find out where it starts: $(cat said)"
grep -q 'It comes from end_station_id in operations.trips' said || wrong "That's not where it starts: $(cat said)"

echo "• Fix it, and take it to production"
grep '^ST-25,' harbour-bikes/README.md >>harbour-bikes/seeds/stations.csv
gremlin try harbour-bikes >said 2>&1 || wrong "The fix doesn't work: $(cat said)"
grep -q 'This fixes it' said || wrong "It doesn't say that this fixes it: $(cat said)"
gremlin run harbour-bikes >said 2>&1 || wrong "It's still broken: $(cat said)"
gremlin deploy harbour-bikes --target prod --dry-run >said 2>&1 || wrong "It can't go to production: $(cat said)"
echo "✓ $(gremlin --version) works here."
