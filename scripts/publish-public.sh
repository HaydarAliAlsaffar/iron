#!/bin/bash
# Pushes the current HEAD to the public repo as one new commit, without local history
# (local commits carry a private email). Usage: scripts/publish-public.sh "<what changed>"
set -eu
MSG="${1:?give a one-line message}"
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"' EXIT
gh repo clone HaydarAliAlsaffar/iron "$WORK/iron" -- --quiet
cd "$WORK/iron"
git rm -rq --ignore-unmatch .
git -C "$ROOT" archive HEAD | tar -x -C .
# Refuse to publish personal data or obvious secrets.
MAIL="$(git -C "$ROOT" config user.email)"
if grep -rIlFe "$MAIL" -e "/Users/$USER" . --exclude-dir=.git ||
   grep -rIlE 'BEGIN [A-Z ]*PRIVATE KEY|ghp_[A-Za-z0-9]{20}|AKIA[0-9A-Z]{16}|sk-[A-Za-z0-9]{20}' . --exclude-dir=.git; then
  echo "Refusing: personal data or a secret is in the files above." >&2; exit 1
fi
git add -A
if git diff --cached --quiet; then echo "Nothing new to publish."; exit 0; fi
ID="275731214+HaydarAliAlsaffar@users.noreply.github.com"
GIT_AUTHOR_NAME=HaydarAliAlsaffar GIT_AUTHOR_EMAIL="$ID" GIT_COMMITTER_NAME=HaydarAliAlsaffar GIT_COMMITTER_EMAIL="$ID" \
  git commit -qm "$MSG"
git push -q origin main
git log --oneline -1
