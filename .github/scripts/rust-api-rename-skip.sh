#!/usr/bin/env bash
# Decides whether the rust-api quarantine may skip a push to main because
# every pushed commit landed through a rename PR (PDASHOSS01-498).
#
# Usage: rust-api-rename-skip.sh <before-sha> <after-sha> <owner/repo>
# Exit 0: skip quarantine. Any other exit: run the strict diff.
#
# A commit counts only when GitHub reports at least one merged PR for it and
# every such PR (a) still carries the `rename` label and (b) has a passing
# Rename guard for that PR: the latest pull_request run of
# .github/workflows/rename-guard.yml on the PR's merged head whose title (the
# workflow's run-name) names this PR number and its current base, with its
# `Rename guard` job concluded `success`. (b) is the real gate: the label is
# mutable after merge (anyone with triage rights can add it), and a bare
# check run on the head SHA is not tied to a PR, so a stacked PR sharing the
# head, or a guard that ran before a retarget, could vouch for it. A skipped
# guard (label absent when it ran), a failed or pending one, an API error, a
# commit with no merged PR and an empty range all fail closed.
#
# Residual gap: the guard checked the PR's base..head diff. With a squash or
# rebase merge, what lands on main can differ from that head (main moved after
# the last guard run). That is far narrower than trusting the label alone.
set -u

before="${1:?before sha}"
after="${2:?after sha}"
repo="${3:?owner/repo}"

if ! commits=$(git rev-list "$before..$after" 2>/dev/null) || [ -z "$commits" ]; then
  echo "rename-skip: no commit range $before..$after; strict diff."
  exit 1
fi

checked=" "
for c in $commits; do
  # One line per merged PR: "<number> <head sha> <base ref> <1 if labelled rename else 0>".
  if ! prs=$(gh api "repos/$repo/commits/$c/pulls" \
      --jq '.[] | select(.merged_at != null) | "\(.number) \(.head.sha) \(.base.ref) \(if any((.labels // [])[]; .name == "rename") then 1 else 0 end)"'); then
    echo "rename-skip: PR lookup failed for $c; strict diff."
    exit 1
  fi
  if [ -z "$prs" ]; then
    echo "rename-skip: $c has no merged PR; strict diff."
    exit 1
  fi
  while read -r number head base labelled; do
    if [ "$labelled" != "1" ]; then
      echo "rename-skip: #$number (for $c) is not labelled rename; strict diff."
      exit 1
    fi
    case "$checked" in *" $number:$head "*) continue ;; esac
    # Must match run-name in .github/workflows/rename-guard.yml.
    export GUARD_TITLE="Rename guard: PR #$number into $base" GUARD_HEAD="$head"
    if ! run_id=$(gh api "repos/$repo/actions/workflows/rename-guard.yml/runs?head_sha=$head&event=pull_request&per_page=100" \
        --jq '[.workflow_runs[] | select(.path == ".github/workflows/rename-guard.yml" and .event == "pull_request" and .head_sha == env.GUARD_HEAD and .display_title == env.GUARD_TITLE)] | max_by(.run_number) | .id // empty'); then
      echo "rename-skip: guard-run lookup failed for #$number head $head; strict diff."
      exit 1
    fi
    conclusions=""
    if [ -n "$run_id" ] && ! conclusions=$(gh api "repos/$repo/actions/runs/$run_id/jobs" \
        --jq '.jobs[] | select(.name == "Rename guard") | (.conclusion // "pending")'); then
      echo "rename-skip: job lookup failed for guard run $run_id (#$number); strict diff."
      exit 1
    fi
    if [ -z "$conclusions" ] || printf '%s\n' "$conclusions" | grep -qvx 'success'; then
      echo "rename-skip: #$number into $base (head $head) has no passing Rename guard (run ${run_id:-none}: $(printf '%s' "$conclusions" | tr '\n' ' ')); strict diff."
      exit 1
    fi
    checked="$checked$number:$head "
  done <<<"$prs"
done

echo "rename-skip: every pushed commit is a merged rename PR whose own Rename guard passed on its merged head."
exit 0
