#!/usr/bin/env bash
# Manual runs verify artifacts. Only a tag push may authorize the publishing jobs.
set -euo pipefail
if [[ $GITHUB_EVENT_NAME == workflow_dispatch ]]; then
    echo "Manual verification only"
    exit 0
fi
tag="v${1:?expected the validated workspace version}"
if [[ $GITHUB_EVENT_NAME != push || $GITHUB_REPOSITORY != budeul-ai/stonetread ||
    $GITHUB_REF_PROTECTED != true || $GITHUB_REF != "refs/tags/$tag" ]]; then
    echo "Publishing requires the protected $tag tag in budeul-ai/stonetread" >&2
    exit 1
fi
test "$(git rev-parse "$GITHUB_REF^{commit}")" = "$GITHUB_SHA"
git merge-base --is-ancestor "$GITHUB_SHA" origin/main

# A maintainer can tag the merge while main's checks are still running.
for workflow in ci docs compatibility; do
    while true; do
        state=$(gh api --method GET "repos/$GITHUB_REPOSITORY/actions/workflows/$workflow.yml/runs" \
            -f branch=main -f event=push -f head_sha="$GITHUB_SHA" -F per_page=1 \
            --jq '.workflow_runs[0] | .conclusion // .status // "missing"')
        case "$state" in
            success) break ;;
            queued|pending|in_progress|requested|waiting) ;;
            missing) if (( SECONDS >= 90 )); then echo "Missing $workflow run on main" >&2; exit 1; fi ;;
            *) echo "$workflow on main for $GITHUB_SHA did not pass ($state)" >&2; exit 1 ;;
        esac
        if (( SECONDS >= 2400 )); then echo "Timed out waiting for main" >&2; exit 1; fi
        echo "Waiting for $workflow on main ($state)"
        sleep 15
    done
done
echo "publish=true" >> "$GITHUB_OUTPUT"
