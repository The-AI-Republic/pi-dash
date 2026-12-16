#!/usr/bin/env bash
# Decides whether the rust-api quarantine may skip a push to main because
# every pushed commit landed through a rename PR (PDASHOSS01-498).
#
# Usage: rust-api-rename-skip.sh <before-sha> <after-sha> <owner/repo>
# Exit 0: skip quarantine. Any other exit: run the strict diff.
#
# A commit counts only when GitHub reports at least one merged PR for it and
# every such PR (a) still carries the `rename` label and (b) has a latest
# `Rename guard` check run from GitHub Actions on its merged head revision
# that concluded `success`. (b) is the real gate: the label alone is mutable
# after merge (anyone with triage rights can add it), while the guard result
# is tied to the exact revision that merged. A skipped guard (label absent
# when it ran), a failed or pending one, an API error, a commit with no
# merged PR and an empty range all fail closed.
set -u

before="${1:?before sha}"
after="${2:?after sha}"
repo="${3:?owner/repo}"

if ! commits=$(git rev-list "$before..$after" 2>/dev/null) || [ -z "$commits" ]; then
  echo "rename-skip: no commit range $before..$after; strict diff."
  exit 1
fi

checked_heads=" "
for c in $commits; do
  # One line per merged PR: "<number> <head sha> <1 if labelled rename else 0>".
  if ! prs=$(gh api "repos/$repo/commits/$c/pulls" \
      --jq '.[] | select(.merged_at != null) | "\(.number) \(.head.sha) \(if any(.labels[]; .name == "rename") then 1 else 0 end)"'); then
    echo "rename-skip: PR lookup failed for $c; strict diff."
    exit 1
  fi
  if [ -z "$prs" ]; then
    echo "rename-skip: $c has no merged PR; strict diff."
    exit 1
  fi
  while read -r number head labelled; do
    if [ "$labelled" != "1" ]; then
      echo "rename-skip: #$number (for $c) is not labelled rename; strict diff."
      exit 1
    fi
    case "$checked_heads" in *" $head "*) continue ;; esac
    if ! conclusions=$(gh api "repos/$repo/commits/$head/check-runs?check_name=Rename%20guard&filter=latest" \
        --jq '.check_runs[] | select(.app.slug == "github-actions") | (.conclusion // "pending")'); then
      echo "rename-skip: check-run lookup failed for #$number head $head; strict diff."
      exit 1
    fi
    if [ -z "$conclusions" ] || printf '%s\n' "$conclusions" | grep -qvx 'success'; then
      echo "rename-skip: #$number head $head has no passing Rename guard ($(printf '%s' "$conclusions" | tr '\n' ' ')); strict diff."
      exit 1
    fi
    checked_heads="$checked_heads$head "
  done <<<"$prs"
done

echo "rename-skip: every pushed commit is a merged rename PR whose Rename guard passed on its merged head."
exit 0
