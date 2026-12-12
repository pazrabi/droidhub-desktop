#!/usr/bin/env bash
set -euo pipefail
cd "$(git rev-parse --show-toplevel)"
branch=$(git branch --show-current)
check_branch() {
  [[ $1 =~ ^auto/[a-z0-9]+(-[a-z0-9]+)*$ ]] || { echo "Expected auto/<slug>" >&2; exit 1; }
}
case ${1:-} in
  start)
    check_branch "auto/${2:-}"
    [[ -z $(git status --porcelain) ]] || { echo 'Use a clean checkout' >&2; exit 1; }
    git fetch origin
    git fetch origin main
    if git ls-remote --exit-code origin "refs/heads/auto/$2"; then
      echo "Branch already exists" >&2
      exit 1
    else
      [[ $? == 2 ]] || exit 1
    fi
    git switch -c "auto/$2" FETCH_HEAD
    ;;
  finish)
    check_branch "$branch"
    [[ -n ${2:-} ]] || exit 2
    git fetch origin main
    git merge-base --is-ancestor FETCH_HEAD HEAD || { echo 'Update branch from main first'; exit 1; }
    if [[ -n $(git status --porcelain) ]]; then
      git add -A
      git diff --cached --check
      git diff --cached --stat
      if git diff --cached --name-only --diff-filter=ACMR | grep -Ei '(^|/)(\.env(\..*)?|\.ssh|secrets?|dist|build)(/|$)|\.(pem|key|p12|zip|log|db|sqlite3?)$'; then
        echo 'Excluded file in index' >&2
        exit 1
      fi
      python3 scripts/agent-release.py bump
      git add desktop/__init__.py pyproject.toml
      git diff --cached --check
      python3 -m compileall -q desktop scripts tests
      git diff --quiet
      git commit -m "$2"
    fi
    [[ $(git rev-parse HEAD) != $(git rev-parse FETCH_HEAD) ]]
    git push -u origin "$branch"
    sha=$(git rev-parse HEAD)
    queue="$(git rev-parse --absolute-git-dir)/agent-ready"
    mkdir -p "$queue"
    printf '%s %s\n' "$branch" "$sha" > "$queue/.$sha.tmp"
    mv "$queue/.$sha.tmp" "$queue/$sha"
    printf 'HANDOFF %s %s (compileall, diff --check)\n' "$branch" "$sha"
    git diff --stat FETCH_HEAD HEAD
    ;;
  release)
    check_branch "${2:-}"
    exec python3 scripts/agent-release.py release "$2"
    ;;
  *) echo 'Usage: agent-flow.sh start <slug> | finish <message> | release auto/<slug>' >&2; exit 2 ;;
esac
