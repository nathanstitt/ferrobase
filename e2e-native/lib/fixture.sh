# fixture.sh — the files of the fixture that run-dev.sh edits, and the restore of them from git. Sourced.
#
# The runner edits these files in place and puts them back when it ends. A `kill -9` skips that, and the next run would
# take the broken text as the original. So each run starts with `fixture_reset`.

FIXTURE_EDITED_FILES=(lib/dev-helper.ts app/dev.tsx packages/notes/schema.ts)

# fixture_reset <fixture dir>: each edited file goes back to its text in HEAD, and the route that a flow adds goes away.
fixture_reset() {
    local dir="$1" file
    rm -f "$dir/app/extra.tsx"
    for file in "${FIXTURE_EDITED_FILES[@]}"; do
        git -C "$dir" checkout -- "$file" || return 1
    done
}
