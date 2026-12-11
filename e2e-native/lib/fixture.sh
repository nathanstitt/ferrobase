# fixture.sh — the files of the fixture that run-dev.sh edits, and the restore of them from git. Sourced.
#
# The runner edits these files in place and puts them back when it ends. A `kill -9` skips that, and the next run would
# take the broken text as the original. So the runner writes a marker file BEFORE it edits a file and removes the marker
# AFTER it restored the file, and each run starts with `fixture_reset`, which restores only the files that a marker
# names. A file that differs from HEAD with no marker is an edit of the developer: the run does not start (it would
# discard the edit).

FIXTURE_EDITED_FILES=(lib/dev-helper.ts app/dev.tsx packages/notes/schema.ts)

# The route that the flow `route` adds. It is untracked, so a marker names it too.
FIXTURE_ADDED_FILES=(app/extra.tsx)

# fixture_markers <fixture dir>: the directory of the markers, in the git directory of the work tree (git status does not
# show it, and a `kill -9` leaves it).
fixture_markers() {
    local git_dir
    git_dir=$(git -C "$1" rev-parse --absolute-git-dir) || return 1
    echo "$git_dir/ferrobase-e2e-edits"
}

# fixture_mark <fixture dir> <file>: the runner is about to change <file>. Call it before the change.
fixture_mark() {
    local markers
    markers=$(fixture_markers "$1") || return 1
    mkdir -p "$markers" && echo "$2" > "$markers/$(echo "$2" | tr '/' '%')"
}

# fixture_unmark <fixture dir> <file>: <file> is restored. Call it after the restore.
fixture_unmark() {
    local markers
    markers=$(fixture_markers "$1") || return 1
    rm -f "$markers/$(echo "$2" | tr '/' '%')"
}

# fixture_reset <fixture dir>: each file that a marker names goes back to its text in HEAD (an added route goes away).
# A file that the runner edits and that differs from HEAD with no marker is the edit of a developer: the function says
# so and returns 1, and the run must not start.
fixture_reset() {
    local dir="$1" markers marker file status=0
    markers=$(fixture_markers "$dir") || return 1
    for marker in "$markers"/*; do
        [ -e "$marker" ] || continue
        file=$(cat "$marker")
        if [[ " ${FIXTURE_ADDED_FILES[*]} " == *" $file "* ]]; then
            rm -f "$dir/$file"
        else
            git -C "$dir" checkout -- "$file" || return 1
        fi
        rm -f "$marker"
    done
    for file in "${FIXTURE_EDITED_FILES[@]}"; do
        if ! git -C "$dir" diff --quiet HEAD -- "$file"; then
            echo "the fixture file $file differs from HEAD and no run of the runner changed it: commit, stash or restore your edit, then run again" >&2
            status=1
        fi
    done
    for file in "${FIXTURE_ADDED_FILES[@]}"; do
        if [ -e "$dir/$file" ]; then
            echo "the fixture has the file $file, which only a flow of the runner adds: remove it, then run again" >&2
            status=1
        fi
    done
    return "$status"
}
