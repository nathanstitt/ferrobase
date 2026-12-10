"""The iOS link set of the fixture's binary and of its bundle (build-binaries.sh, lib/record.sh).

  python3 -I ios-link-set.py linked <ios dir> <one package dir>   what the Release pod compiled, as One reads it
  python3 -I ios-link-set.py bundle <build-native output dir>      the bundle's own set (native.json iosLinkSet)

Each prints one line of compact JSON: {"groups": [...], "frameworks": [...]}, both lists sorted. That is the form of a
binary's link-set record (ferrobase_build::LinkedSet).

`linked` follows One's `compiledGroups` and `assertLinkSet` (src/cli/iosLinkSet.ts): the groups are the catalog groups
whose flag ONE_GROUP_<GROUP> is in SWIFT_ACTIVE_COMPILATION_CONDITIONS of Pods/Target Support Files/One/One.release
.xcconfig; the frameworks are ONE_IOS_SDK_FRAMEWORKS of OneSDKBindings.release.xcconfig (none when that file is
absent). A missing One xcconfig is an error: then the pod links every group, which no release binary of the fixture
may do.
"""

import json
import os
import re
import sys


def record(groups, frameworks):
    return json.dumps({"groups": sorted(set(groups)), "frameworks": sorted(set(frameworks))}, separators=(",", ":"))


def linked(ios, one):
    support = os.path.join(ios, "Pods", "Target Support Files")
    one_config = os.path.join(support, "One", "One.release.xcconfig")
    if not os.path.isfile(one_config):
        sys.exit(f"error: no {one_config}: run pod install (one prebuild) first")
    with open(one_config, encoding="utf-8") as f:
        line = next((t for t in f.read().split("\n") if t.startswith("SWIFT_ACTIVE_COMPILATION_CONDITIONS =")), "")
    flags = set(re.findall(r"ONE_GROUP_[A-Z0-9_]+", line))
    with open(os.path.join(one, "ios-link-set.json"), encoding="utf-8") as f:
        catalog = json.load(f)["groups"]
    groups = [g for g in catalog if f"ONE_GROUP_{g.upper()}" in flags]
    sdk_config = os.path.join(support, "OneSDKBindings", "OneSDKBindings.release.xcconfig")
    frameworks = []
    if os.path.isfile(sdk_config):
        with open(sdk_config, encoding="utf-8") as f:
            found = re.search(r"^ONE_IOS_SDK_FRAMEWORKS = *(.*)$", f.read(), re.M)
        frameworks = found.group(1).split() if found else []
    return record(groups, frameworks)


def bundle(out):
    with open(os.path.join(out, "native.json"), encoding="utf-8") as f:
        native = json.load(f)
    if "iosLinkSet" not in native:
        sys.exit(f"error: {out}/native.json has no iosLinkSet (not an iOS build)")
    return record(native["iosLinkSet"]["groups"], native["iosLinkSet"]["frameworks"])


def main():
    if len(sys.argv) == 4 and sys.argv[1] == "linked":
        print(linked(sys.argv[2], sys.argv[3]))
    elif len(sys.argv) == 3 and sys.argv[1] == "bundle":
        print(bundle(sys.argv[2]))
    else:
        sys.exit("usage: ios-link-set.py linked <ios dir> <one dir> | bundle <build-native output dir>")


if __name__ == "__main__":
    main()
