# shellcheck shell=bash
# The flavor of React Native's prebuilt iOS pods for build-binaries.sh (sourced; bash).
#
#   ios_prebuilt_flavor_unknown <Pods dir>
#       writes `in-progress` into <pod>/.last_build_configuration of each prebuilt pod whose directory exists
#       (React-Core-prebuilt, hermes-engine, ReactNativeDependencies). Prints one line for each pod. 0 when done (also
#       when <Pods dir> or a pod does not exist: nothing is made); 1 when a marker cannot be written.
#
# Why: a build phase of each of these pods (replace-rncore-version.js, replace_hermes_version.js,
# replace_dependencies_version.js of React Native) extracts the tarball of the configuration that Xcode builds only when
# the marker differs from it, and takes "no marker" as Debug. A Pods tree with the Release files and no marker (a copied
# release prebuild; seen in the NB-1 run) then links a Debug build against the Release frameworks, and the link fails.
# `in-progress` is React Native's own value for "the swap did not finish": it differs from each configuration, so the
# phase always extracts the files of the configuration being built. Cost: three local tarballs extracted once more.

ios_prebuilt_flavor_unknown() {
    local pods="$1" pod old
    [ -d "$pods" ] || return 0
    for pod in React-Core-prebuilt hermes-engine ReactNativeDependencies; do
        [ -d "$pods/$pod" ] || continue
        old=missing
        [ ! -f "$pods/$pod/.last_build_configuration" ] || old=$(cat "$pods/$pod/.last_build_configuration")
        printf 'in-progress' > "$pods/$pod/.last_build_configuration" \
            || { echo "error: cannot write $pods/$pod/.last_build_configuration" >&2; return 1; }
        echo "ios prebuilt: $pod marker $old -> in-progress (its build phase extracts the flavor of this build)"
    done
}
