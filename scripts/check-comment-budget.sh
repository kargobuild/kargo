#!/bin/sh
# Fails when a Rust file carries more narration than its code can justify.
#
# Counts `//` and `//!` -- the prose a reader did not ask for -- per hundred
# code lines, and fails past LIMIT. Exactly `///` is not counted -- `////` is an
# ordinary comment, not a doc one -- because `missing_docs` requires a doc on
# every public item, so a data module would fail for documentation the compiler
# demands. `# Errors`, `# Panics` and `# Safety` headers are not
# counted either, for the same reason, and files under FLOOR code lines are
# skipped, because a module-doc stub is all comment by design.
#
# Files over the limit are listed in comment-budget-baseline and may stay over
# but must not grow; a line whose file now fits must go.
#
#   check-comment-budget.sh              # gate
#   check-comment-budget.sh --list       # every file, worst ratio first
#   check-comment-budget.sh <path>...    # just these files
set -u

LIMIT=20
FLOOR=40
BASELINE="$(dirname "$0")/comment-budget-baseline"
LIST=0
FILES=""

case "${1:-}" in
    --list) LIST=1 ;;
    '') ;;
    -*) echo "usage: check-comment-budget.sh [--list | <path>...]" >&2; exit 2 ;;
    *) FILES="$*" ;;
esac

measure() {
    awk -v floor="$FLOOR" '
        /^[[:space:]]*\/\/[\/!]?[[:space:]]*#[[:space:]]*(Errors|Panics|Safety)/ { next }
        /^[[:space:]]*\/\/[\/!]?[[:space:]]*$/ { next }
        /^[[:space:]]*\/\/\/([^\/]|$)/ { next }
        /^[[:space:]]*\/\// { comments++; next }
        /[^[:space:]]/ { code++ }
        END {
            if (code < floor) { print 0; exit }
            printf "%d\n", (comments * 100) / code
        }
    ' "$1"
}

# The ratio recorded for a file, or the limit when it is not baselined. Strips a
# trailing CR so a baseline checked out with CRLF cannot feed `\r` into test.
allowed() {
    awk -v f="$1" -v limit="$LIMIT" '
        { sub(/\r$/, "") }
        !/^[ \t]*(#|$)/ && $2 == f { print $1; found = 1; exit }
        END { if (!found) print limit }
    ' "$BASELINE"
}

targets() {
    if [ -n "$FILES" ]; then
        printf '%s\n' $FILES
    else
        find crates -path '*/src/*' -name '*.rs' | tr '\\' '/' | sort
    fi
}

if [ "$LIST" -eq 1 ]; then
    targets | while read -r file; do
        [ -f "$file" ] && printf '%3d %s\n' "$(measure "$file")" "$file"
    done | sort -rn
    exit 0
fi

if [ ! -f "$BASELINE" ]; then
    echo "check-comment-budget: no baseline at $BASELINE" >&2
    exit 1
fi

failures=0
fail() {
    if [ "$failures" -eq 0 ]; then
        echo "error: comment budget exceeded (limit ${LIMIT} comment lines per 100 code)" >&2
    fi
    failures=$((failures + 1))
    printf '%3d (allowed %s) %s\n' "$1" "$2" "$3" >&2
}

measured=""
for file in $(targets); do
    case "$file" in *.rs) ;; *) continue ;; esac
    [ -f "$file" ] || continue
    pct="$(measure "$file")"
    cap="$(allowed "$file")"
    measured="$measured$file
"
    [ "$pct" -gt "$cap" ] && fail "$pct" "$cap" "$file"
done

# A baseline line whose file now fits has to go, so the list stays a record of
# what is still owed rather than a ceiling nobody has to meet. Only checked on a
# whole-tree run, since a single-file run measured nothing else.
if [ -z "$FILES" ]; then
    for listed in $(awk '{ sub(/\r$/, "") } !/^[ \t]*(#|$)/ { print $2 }' "$BASELINE"); do
        if [ ! -f "$listed" ]; then
            fail 0 "-" "$listed (baselined but gone; delete its line)"
        elif [ "$(measure "$listed")" -le "$LIMIT" ]; then
            fail "$(measure "$listed")" "$LIMIT" "$listed (now within budget; delete its line)"
        fi
    done
fi

if [ "$failures" -ne 0 ]; then
    cat >&2 <<'EOF'

Cut the prose. A comment earns its place only when it says something the code
cannot, in as few words as that takes. Delete restatements, background, and any
sentence that would survive being removed. See ## Code Comments in CLAUDE.md.
EOF
    exit 1
fi

printf 'comment budget: every file within %d comment lines per 100 code\n' "$LIMIT" >&2
