#!/bin/bash
# Puts a packaged build up as a release of this repository on our Forgejo (private, for our own machines): the tag's
# release page with the zip and its SHA-256. The tag must already be pushed to the git server (Forgejo mirrors it from
# there a few seconds later). Tags are v<core version>-w<n>, e.g. v0.1.9-w1; a release's tag is never moved.
#   git tag -a v0.1.9-w1 -m "..." && git push origin v0.1.9-w1
#   tools/package.sh target/win v0.1.9-w1
#   tools/publish.sh v0.1.9-w1 target/release/yorishiro-v0.1.9-w1-x86_64.zip [notes.md]
# FORGEJO_URL (the Forgejo's address), FORGEJO_TOKEN_FILE (a token with repository read and write), FORGEJO_REPO
# (default koshizu/yorishiro-windows): from the environment or local.env beside the repository's root (not in git).
set -euo pipefail
ROOT=$(cd "$(dirname "$0")/.." && pwd)
[ -f "$ROOT/local.env" ] && { set -a; . "$ROOT/local.env"; set +a; }
TAG=${1:?usage: publish.sh <tag> <zip> [notes.md]}
ZIP=${2:?usage: publish.sh <tag> <zip> [notes.md]}
NOTES=${3:-}
URL=${FORGEJO_URL:?set FORGEJO_URL (local.env)}
REPO=${FORGEJO_REPO:-koshizu/yorishiro-windows}
TOKEN=$(cat "${FORGEJO_TOKEN_FILE:?set FORGEJO_TOKEN_FILE (local.env)}")
API=$URL/api/v1/repos/$REPO
[ -f "$ZIP" ] || { echo "no $ZIP"; exit 1; }
api() { curl -sS -f -H "Authorization: token $TOKEN" "$@"; }

# the mirror gets the tag after the push to the git server
for i in $(seq 1 30); do
	api "$API/tags/$TAG" > /dev/null 2>&1 && break
	[ "$i" = 30 ] && { echo "Forgejo has no tag $TAG (pushed to the git server?)"; exit 1; }
	sleep 2
done

body=$(python3 - "$TAG" "$NOTES" <<'EOF'
import json, sys
tag, notes = sys.argv[1], sys.argv[2]
text = open(notes, encoding="utf-8").read() if notes else ""
print(json.dumps({"tag_name": tag, "name": tag, "body": text, "draft": False, "prerelease": False}))
EOF
)
id=$(api "$API/releases/tags/$TAG" 2>/dev/null | python3 -c 'import json,sys; print(json.load(sys.stdin)["id"])' 2>/dev/null || true)
if [ -z "$id" ]; then
	id=$(api -X POST -H "Content-Type: application/json" -d "$body" "$API/releases" \
		| python3 -c 'import json,sys; print(json.load(sys.stdin)["id"])')
	echo "release $TAG created"
else
	[ -n "$NOTES" ] && api -X PATCH -H "Content-Type: application/json" -d "$body" "$API/releases/$id" > /dev/null
	echo "release $TAG exists, adding to it"
fi

sum=$(mktemp -d)/$(basename "$ZIP").sha256
(cd "$(dirname "$ZIP")" && sha256sum "$(basename "$ZIP")") > "$sum"
for f in "$ZIP" "$sum"; do
	name=$(basename "$f")
	# an asset of the same name is replaced
	old=$(api "$API/releases/$id/assets" | python3 -c "import json,sys; print(' '.join(str(a['id']) for a in json.load(sys.stdin) if a['name'] == '$name'))")
	for a in $old; do api -X DELETE "$API/releases/$id/assets/$a" > /dev/null; done
	api -X POST -F "attachment=@$f" "$API/releases/$id/assets?name=$name" > /dev/null
	echo "uploaded $name ($(du -h "$f" | cut -f1))"
done
echo "$URL/$REPO/releases/tag/$TAG"
