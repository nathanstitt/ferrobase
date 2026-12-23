# shellcheck shell=bash
# fixture.sh — the files of the fixture that run-dev.sh edits, and the restore of them from git. Sourced.
#
# The runner edits these files in place and puts them back when it ends. A `kill -9` skips that, and the next run would
# take the broken text as the original. So the runner writes a marker file BEFORE it edits a file and removes the marker
# AFTER it restored the file, and each run starts with `fixture_reset`, which restores only the files that a marker
# names. A file that differs from HEAD with no marker is an edit of the developer: the run does not start (it would
# discard the edit).

FIXTURE_EDITED_FILES=(lib/dev-helper.ts app/dev.tsx packages/notes/schema.ts)

# The files that the flows add: the route of the flow `route`, and the file that no module uses and the repair of a
# failed import of the flow `unused`. They are untracked, so a marker names them too.
FIXTURE_ADDED_FILES=(app/extra.tsx native-lab/notes.md lib/fresh-value.ts)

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

# fixture_record <fixture dir> <file>: the runner finished a change of <file>. The marker gets the hash of the text that
# the runner wrote, so the reset can tell the runner's edit from an edit that a developer made after a kill. Call it
# after each change.
fixture_record() {
    local markers hash
    markers=$(fixture_markers "$1") || return 1
    hash=$(git -C "$1" hash-object -- "$1/$2") || return 1
    printf '%s\n%s\n' "$2" "$hash" > "$markers/$(echo "$2" | tr '/' '%')"
}

# fixture_unmark <fixture dir> <file>: <file> is restored. Call it after the restore.
fixture_unmark() {
    local markers
    markers=$(fixture_markers "$1") || return 1
    rm -f "$markers/$(echo "$2" | tr '/' '%')"
}

# fixture_remove_added <fixture dir> <file>: an added file goes away, and its directory too when the file was its only
# entry (native-lab/ of the flow `unused`; a directory with other files stays).
fixture_remove_added() {
    rm -f "$1/$2"
    rmdir "$(dirname "$1/$2")" 2> /dev/null || true
}

# fixture_reset <fixture dir>: each file that a marker names goes back to its text in HEAD (an added route goes away).
# A file that the runner edits and that differs from HEAD with no marker is the edit of a developer: the function says
# so and returns 1, and the run must not start.
fixture_reset() {
    local dir="$1" markers marker file recorded current status=0 refused=" "
    markers=$(fixture_markers "$dir") || return 1
    for marker in "$markers"/*; do
        [ -e "$marker" ] || continue
        file=$(sed -n 1p "$marker")
        recorded=$(sed -n 2p "$marker")
        # A marker with a hash: the file must still have the runner's text. Else the developer changed it after the kill,
        # and the restore would discard that edit.
        if [ -n "$recorded" ] && [ -e "$dir/$file" ]; then
            current=$(git -C "$dir" hash-object -- "$dir/$file") || return 1
            if [ "$current" != "$recorded" ]; then
                echo "the fixture file $file was changed after the last run of the runner stopped: your edit is kept; commit, stash or restore it, then run again" >&2
                refused+="$file "
                status=1
                rm -f "$marker"
                continue
            fi
        fi
        if [[ " ${FIXTURE_ADDED_FILES[*]} " == *" $file "* ]]; then
            fixture_remove_added "$dir" "$file"
        else
            git -C "$dir" checkout -- "$file" || return 1
        fi
        rm -f "$marker"
    done
    for file in "${FIXTURE_EDITED_FILES[@]}"; do
        [[ "$refused" == *" $file "* ]] && continue
        if ! git -C "$dir" diff --quiet HEAD -- "$file"; then
            echo "the fixture file $file differs from HEAD and no run of the runner changed it: commit, stash or restore your edit, then run again" >&2
            status=1
        fi
    done
    for file in "${FIXTURE_ADDED_FILES[@]}"; do
        [[ "$refused" == *" $file "* ]] && continue
        if [ -e "$dir/$file" ]; then
            echo "the fixture has the file $file, which only a flow of the runner adds: remove it, then run again" >&2
            status=1
        fi
    done
    return "$status"
}
