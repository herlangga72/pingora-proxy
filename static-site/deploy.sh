#!/usr/bin/env bash
# Deploy the static site to Firebase Hosting.
#
# Uses the Firebase CLI when it is logged in, otherwise falls back to the
# Hosting REST API with the current gcloud access token.
#
# Usage:
#   ./deploy.sh                 # uses default project from .firebaserc
#   ./deploy.sh <project-id>    # deploy to a specific Firebase project
set -euo pipefail

cd "$(dirname "$0")"

project="${1:-$(node -p "JSON.parse(require('fs').readFileSync('.firebaserc','utf8')).projects.default")}"

if [ "$project" = "your-firebase-project-id" ]; then
  echo "Set your project id in .firebaserc first, or run: ./deploy.sh <project-id>" >&2
  exit 1
fi

fb() {
  if command -v firebase >/dev/null 2>&1; then
    firebase "$@"
  else
    node_modules/.bin/firebase "$@"
  fi
}

logged_in=""
if [ -x node_modules/.bin/firebase ] || command -v firebase >/dev/null 2>&1; then
  if fb login:list 2>/dev/null | grep -q '@'; then
    logged_in=1
  fi
fi

if [ -n "$logged_in" ]; then
  fb deploy --only hosting --project "$project"
else
  echo "Firebase CLI is not logged in; using the Hosting REST API via gcloud."
  node deploy-api.mjs "$project"
fi
