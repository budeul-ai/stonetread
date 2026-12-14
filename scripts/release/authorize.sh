#!/usr/bin/env bash
# Verify is always read-only. Publishing is only valid for a reviewed tag on main.
set -euo pipefail
tag="v${1:?expected the validated workspace version}"
if [[ $OPERATION == verify ]]; then
    exit 0
fi
if [[ $OPERATION != publish || $GITHUB_EVENT_NAME != workflow_dispatch ||
    $GITHUB_REPOSITORY != budeul-ai/stonetread || $GITHUB_REF_PROTECTED != true ||
    $GITHUB_REF != "refs/tags/$tag" || $CONFIRM != "$tag" ]]; then
    echo "Publishing requires a protected $tag tag and matching confirmation in budeul-ai/stonetread" >&2
    exit 1
fi
test "$(git rev-parse "$GITHUB_REF^{commit}")" = "$GITHUB_SHA"
git merge-base --is-ancestor "$GITHUB_SHA" origin/main
for workflow in ci docs compatibility; do
    conclusion=$(gh api --method GET "repos/$GITHUB_REPOSITORY/actions/workflows/$workflow.yml/runs" \
        -f branch=main -f event=push -f head_sha="$GITHUB_SHA" -F per_page=1 \
        --jq '.workflow_runs[0].conclusion')
    if [[ $conclusion != success ]]; then
        echo "No successful $workflow run on main for $GITHUB_SHA (latest: $conclusion)" >&2
        exit 1
    fi
done
