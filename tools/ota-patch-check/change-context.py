#!/usr/bin/env python3
"""change-context.py <patch> <file> <path in the patch>

Changes one line of <file> that is context of the last hunk of <path> in <patch> (a line that occurs one
time in the file): it appends " // changed". tools/ota-patch-check.sh uses it to prove that the patch does
not apply in part when one hunk does not fit. Prints the line that it changed.
"""
import sys


def main(argv):
    if len(argv) != 3:
        print(__doc__, file=sys.stderr)
        return 2
    patch, target, path = argv
    with open(patch, encoding="utf-8") as handle:
        lines = handle.read().split("\n")
    in_file, context = False, []
    for line in lines:
        if line.startswith("diff --git"):
            in_file = line.endswith(" b/" + path)
        elif in_file and line.startswith("@@"):
            context = []
        elif in_file and line.startswith(" ") and line.strip():
            context.append(line[1:])
    with open(target, encoding="utf-8") as handle:
        text = handle.read()
    unique = [line for line in context if text.count(line + "\n") == 1]
    if not unique:
        print(f"error: the last hunk of {path} has no context line that occurs one time", file=sys.stderr)
        return 1
    with open(target, "w", encoding="utf-8") as handle:
        handle.write(text.replace(unique[0] + "\n", unique[0] + " // changed\n"))
    print(unique[0])
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
