//! The `patchedDependencies` of a pnpm workspace, as pnpm reads them: the YAML map of `pnpm-workspace.yaml` (each YAML
//! form: block or flow map, quoted keys, comments), and the version part of a key (an exact version or an npm range).
//! The fingerprint and `ferrobase ota patch` read the file with this one reader (ruling after Task 18).

use yaml_rust2::Yaml;

/// The entries of the top-level `patchedDependencies` of a `pnpm-workspace.yaml`: (key, patch file). No such key, or a
/// null value: no entries.
///
/// # Errors
///
/// The reason when the text is not YAML, its top level is not a map, or `patchedDependencies` is not a map of texts.
pub fn workspace_patched_dependencies(text: &str) -> Result<Vec<(String, String)>, String> {
    let documents = yaml_rust2::YamlLoader::load_from_str(text).map_err(|error| format!("it is not YAML: {error}"))?;
    let map = match documents.into_iter().next() {
        None | Some(Yaml::Null) => return Ok(vec![]),
        Some(Yaml::Hash(map)) => map,
        Some(_) => return Err("its top level is not a map".to_string()),
    };
    let wrong = || "patchedDependencies must map package names to patch files".to_string();
    match map.get(&Yaml::String("patchedDependencies".to_string())) {
        None | Some(Yaml::Null) => Ok(vec![]),
        Some(Yaml::Hash(entries)) => entries
            .iter()
            .map(|(key, value)| match (key, value) {
                (Yaml::String(key), Yaml::String(value)) => Ok((key.clone(), value.clone())),
                _ => Err(wrong()),
            })
            .collect(),
        Some(_) => Err(wrong()),
    }
}

/// Is the `patchedDependencies` key `key` (`name`, `name@<version or range>`, `@scope/name@<…>`) a patch of the
/// package `name` at `version`? A key with no version part is for each version; a version part is read as an npm
/// range (an exact version is a range too), as pnpm reads it.
///
/// # Errors
///
/// The reason when the key names `name` and its version part is not an npm range.
pub fn patch_key_includes(key: &str, name: &str, version: &str) -> Result<bool, String> {
    let at = key.char_indices().skip(1).find(|(_, c)| *c == '@').map(|(i, _)| i);
    let (key_name, range) = match at {
        Some(at) => (&key[..at], Some(&key[at + 1..])),
        None => (key, None),
    };
    if key_name != name {
        return Ok(false);
    }
    let Some(range) = range else { return Ok(true) };
    let version = Version::parse(version).ok_or_else(|| format!("{version:?} is not a version"))?;
    range_includes(range, &version).ok_or_else(|| format!("the key {key:?} has no npm version or range after the name"))
}

/// A version: major, minor, patch and the pre-release parts.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Version {
    numbers: [u64; 3],
    pre: Vec<String>,
}

/// npm's `MAX_SAFE_INTEGER`: a larger number of a version is not valid (review 19).
const MAX_NUMBER: u64 = 9_007_199_254_740_991;

/// A number of a version: `0` or a digit 1 to 9 and more digits, at most [`MAX_NUMBER`].
fn number(text: &str) -> Option<u64> {
    let valid = text == "0" || (text.starts_with(|c: char| ('1'..='9').contains(&c)) && text.bytes().all(|b| b.is_ascii_digit()));
    if valid { text.parse().ok().filter(|n| *n <= MAX_NUMBER) } else { None }
}

/// The pre-release parts of `1.2.3-<text>`: dot-separated, each not empty, of `[0-9A-Za-z-]`, a number with no leading zero.
fn pre_release(text: &str) -> Option<Vec<String>> {
    let parts: Vec<String> = text.split('.').map(str::to_string).collect();
    let valid = parts.iter().all(|part| {
        !part.is_empty()
            && part.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
            && (!part.bytes().all(|b| b.is_ascii_digit()) || number(part).is_some())
    });
    valid.then_some(parts)
}

/// The build part of `1.2.3+<text>`: dot-separated, each not empty, of `[0-9A-Za-z-]`.
fn build_part(text: &str) -> bool {
    text.split('.').all(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'))
}

impl Version {
    fn parse(text: &str) -> Option<Version> {
        match Partial::parse(text)? {
            Partial { numbers: [Some(major), Some(minor), Some(patch)], pre } => Some(Version { numbers: [major, minor, patch], pre }),
            _ => None,
        }
    }

    fn new(major: u64, minor: u64, patch: u64) -> Version {
        Version { numbers: [major, minor, patch], pre: vec![] }
    }

    /// `major.minor.patch-0`: the least version of that tuple, for an upper bound that leaves out its pre-releases.
    fn floor(major: u64, minor: u64, patch: u64) -> Version {
        Version { numbers: [major, minor, patch], pre: vec!["0".to_string()] }
    }
}

impl Ord for Version {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        use std::cmp::Ordering;
        self.numbers.cmp(&other.numbers).then_with(|| match (self.pre.is_empty(), other.pre.is_empty()) {
            (true, true) => Ordering::Equal,
            (true, false) => Ordering::Greater,
            (false, true) => Ordering::Less,
            (false, false) => {
                for (a, b) in self.pre.iter().zip(&other.pre) {
                    let order = match (number(a), number(b)) {
                        (Some(a), Some(b)) => a.cmp(&b),
                        (Some(_), None) => Ordering::Less,
                        (None, Some(_)) => Ordering::Greater,
                        (None, None) => a.cmp(b),
                    };
                    if order != Ordering::Equal {
                        return order;
                    }
                }
                self.pre.len().cmp(&other.pre.len())
            }
        })
    }
}

impl PartialOrd for Version {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

/// A version that can stop after the major or the minor number, or have `x`, `X` or `*` for a number (`None`).
struct Partial {
    numbers: [Option<u64>; 3],
    pre: Vec<String>,
}

impl Partial {
    fn parse(text: &str) -> Option<Partial> {
        // As npm (review 19): one `v` before the version (`=v1.2.3`; the `=` is the operator, so `==1.2.3` and
        // `v=1.2.3` are no ranges); a build part after a partial version too (`2.24+build`); a pre-release only after
        // three parts, and none of a wildcard (`2.24.x-rc` is `2.24.x`).
        let text = text.strip_prefix('v').unwrap_or(text);
        let (text, build) = text.split_once('+').map_or((text, None), |(a, b)| (a, Some(b)));
        let (text, pre) = text.split_once('-').map_or((text, None), |(a, b)| (a, Some(b)));
        let parts: Vec<&str> = text.split('.').collect();
        if parts.is_empty() || parts.len() > 3 || (pre.is_some() && parts.len() != 3) {
            return None;
        }
        let mut numbers = [None; 3];
        let mut wild = false;
        for (slot, part) in numbers.iter_mut().zip(&parts) {
            if matches!(*part, "x" | "X" | "*") {
                wild = true;
            } else if wild {
                return None;
            } else {
                *slot = Some(number(part)?);
            }
        }
        if build.is_some_and(|build| !build_part(build)) {
            return None;
        }
        let pre = match pre {
            Some(pre) if !wild => pre_release(pre)?,
            // npm drops the pre-release of a wildcard (its text must still be a pre-release).
            Some(pre) => {
                pre_release(pre)?;
                vec![]
            }
            None => vec![],
        };
        Some(Partial { numbers, pre })
    }
}

#[derive(Clone, Copy)]
enum Op {
    Lt,
    Le,
    Gt,
    Ge,
    Eq,
}

/// One comparator; a set of them all hold for a version in the range.
struct Comparator {
    op: Op,
    version: Version,
}

impl Comparator {
    fn holds(&self, version: &Version) -> bool {
        match self.op {
            Op::Lt => version < &self.version,
            Op::Le => version <= &self.version,
            Op::Gt => version > &self.version,
            Op::Ge => version >= &self.version,
            Op::Eq => version == &self.version,
        }
    }
}

fn at_least(version: Version) -> Comparator {
    Comparator { op: Op::Ge, version }
}

fn below(version: Version) -> Comparator {
    Comparator { op: Op::Lt, version }
}

/// A set that no version meets.
fn nothing() -> Vec<Comparator> {
    vec![below(Version::floor(0, 0, 0))]
}

/// Is `version` in the npm range `range`? `None` when `range` is not an npm range.
fn range_includes(range: &str, version: &Version) -> Option<bool> {
    let mut found = false;
    for part in range.split("||") {
        let set = comparator_set(part.trim())?;
        found |= set_holds(&set, version);
    }
    Some(found)
}

/// npm's rule: each comparator holds, and a pre-release version is in the set only when a comparator of the set has a
/// pre-release of the same major, minor and patch.
fn set_holds(set: &[Comparator], version: &Version) -> bool {
    set.iter().all(|comparator| comparator.holds(version))
        && (version.pre.is_empty()
            || set.iter().any(|comparator| !comparator.version.pre.is_empty() && comparator.version.numbers == version.numbers))
}

/// The comparators of one part of a range (between `||`): a hyphen range, or comparators separated by spaces.
fn comparator_set(text: &str) -> Option<Vec<Comparator>> {
    let words: Vec<&str> = text.split_whitespace().collect();
    if let [low, "-", high] = words.as_slice() {
        return hyphen(low, high);
    }
    // An operator and its version can have spaces between them (`>= 1.2.3`).
    let mut tokens: Vec<String> = vec![];
    let mut pending = String::new();
    for word in words {
        // An operator is one word: `> = 1.2.3` is no range (review 19).
        if !pending.is_empty() && word.starts_with(['<', '>', '=', '~', '^']) {
            return None;
        }
        pending.push_str(word);
        if !matches!(pending.as_str(), "<" | "<=" | ">" | ">=" | "=" | "~" | "~>" | "^") {
            tokens.push(std::mem::take(&mut pending));
        }
    }
    if !pending.is_empty() {
        return None;
    }
    let mut set = vec![];
    for token in tokens {
        set.extend(comparators(&token)?);
    }
    Some(set)
}

/// `low - high`: from `low` (missing numbers are 0) to `high` (missing numbers make it the end of that number).
fn hyphen(low: &str, high: &str) -> Option<Vec<Comparator>> {
    let (low, high) = (Partial::parse(low)?, Partial::parse(high)?);
    let mut set = vec![];
    if let [Some(major), minor, patch] = low.numbers {
        set.push(at_least(Version { numbers: [major, minor.unwrap_or(0), patch.unwrap_or(0)], pre: low.pre }));
    }
    match high.numbers {
        [Some(major), Some(minor), Some(patch)] => {
            set.push(Comparator { op: Op::Le, version: Version { numbers: [major, minor, patch], pre: high.pre } });
        }
        [Some(major), Some(minor), None] => set.push(below(Version::floor(major, minor.checked_add(1)?, 0))),
        [Some(major), None, _] => set.push(below(Version::floor(major.checked_add(1)?, 0, 0))),
        [None, ..] => {}
    }
    Some(set)
}

/// The comparators of one token: an operator (`<`, `<=`, `>`, `>=`, `=`, `~`, `~>`, `^`, or none) and a partial
/// version, as npm desugars it.
fn comparators(token: &str) -> Option<Vec<Comparator>> {
    let operators = ["<=", ">=", "~>", "<", ">", "=", "~", "^"];
    let (op, rest) = operators.iter().find_map(|op| token.strip_prefix(op).map(|rest| (*op, rest))).unwrap_or(("", token));
    let partial = Partial::parse(rest)?;
    let Partial { numbers, pre } = partial;
    let full = |major, minor, patch| Version { numbers: [major, minor, patch], pre: pre.clone() };
    let next = |n: u64| n.checked_add(1);
    Some(match (op, numbers) {
        (_, [None, ..]) => match op {
            "<" | ">" => nothing(),
            _ => vec![],
        },
        ("" | "=", [Some(major), None, _]) => vec![at_least(Version::new(major, 0, 0)), below(Version::floor(next(major)?, 0, 0))],
        ("" | "=", [Some(major), Some(minor), None]) => {
            vec![at_least(Version::new(major, minor, 0)), below(Version::floor(major, next(minor)?, 0))]
        }
        ("" | "=", [Some(major), Some(minor), Some(patch)]) => vec![Comparator { op: Op::Eq, version: full(major, minor, patch) }],
        ("~" | "~>", [Some(major), None, _]) => vec![at_least(Version::new(major, 0, 0)), below(Version::floor(next(major)?, 0, 0))],
        ("~" | "~>", [Some(major), Some(minor), patch]) => {
            vec![at_least(full(major, minor, patch.unwrap_or(0))), below(Version::floor(major, next(minor)?, 0))]
        }
        ("^", [Some(major), None, _]) => vec![at_least(Version::new(major, 0, 0)), below(Version::floor(next(major)?, 0, 0))],
        ("^", [Some(major), Some(minor), patch]) => {
            let upper = if major > 0 {
                Version::floor(next(major)?, 0, 0)
            } else if minor > 0 || patch.is_none() {
                Version::floor(0, next(minor)?, 0)
            } else {
                Version::floor(0, 0, next(patch.unwrap_or(0))?)
            };
            vec![at_least(full(major, minor, patch.unwrap_or(0))), below(upper)]
        }
        (_, [Some(major), Some(minor), Some(patch)]) => {
            let op = match op {
                "<" => Op::Lt,
                "<=" => Op::Le,
                ">" => Op::Gt,
                _ => Op::Ge,
            };
            vec![Comparator { op, version: full(major, minor, patch) }]
        }
        // A comparison with a partial version: the bound of the range of versions that it names.
        (_, [Some(major), minor, _]) => {
            let (start, end) = match minor {
                Some(minor) => (Version::new(major, minor, 0), Version::floor(major, next(minor)?, 0)),
                None => (Version::new(major, 0, 0), Version::floor(next(major)?, 0, 0)),
            };
            match op {
                "<" => vec![below(Version { pre: vec!["0".to_string()], ..start })],
                "<=" => vec![below(end)],
                ">" => vec![at_least(Version { pre: vec![], ..end })],
                _ => vec![at_least(start)],
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Cases checked against npm's `semver` 7.8.6 (`semver.satisfies`, `semver.validRange`).
    #[test]
    fn ranges_agree_with_npm_semver() {
        let cases = [
            ("2.24.0", "^2", Some(true)),
            ("2.24.0", "~2.24", Some(true)),
            ("2.24.0", "2.24 - 3", Some(true)),
            ("2.24.0", "<3.0.0-0", Some(true)),
            ("2.24.0", ">2.24.0-rc.1", Some(true)),
            ("2.24.0", "", Some(true)),
            ("2.24.0", "^0.2.24", Some(false)),
            ("2.24.0", "1.0.0 - 2.23.9", Some(false)),
            ("2.24.0", ">2.24.0", Some(false)),
            ("2.24.0", ">2.23", Some(true)),
            ("2.24.0", ">2", Some(false)),
            ("2.24.0", "<=2.24", Some(true)),
            ("2.24.0", "<2.24", Some(false)),
            ("2.24.0-rc.1", "^2.24.0", Some(false)),
            ("2.24.0-rc.1", ">=2.24.0-rc.0", Some(true)),
            ("0.0.3", "^0.0.3", Some(true)),
            ("0.0.4", "^0.0.3", Some(false)),
            ("2.24.0", "not-a-range", None),
            ("2.24.0", "^2.24.0.1", None),
            ("2.24.0", ">=2 <", None),
            ("2.24.0", "01.2.3", None),
        ];
        for (version, range, expected) in cases {
            let version = Version::parse(version).unwrap();
            assert_eq!(range_includes(range, &version), expected, "{range}");
        }
    }

    /// The 92 cases of review 19, written by `tools/npm-range-vectors.cjs` with npm's `semver` 7.8.6: among them `==`
    /// and an operator split by a space (refused), `2.24.x-rc` and `2.24+build` (accepted), and a number above
    /// 2^53 - 1 (refused).
    #[test]
    fn ranges_agree_with_the_npm_vectors() {
        let text = include_str!("npm-range-vectors.tsv");
        let mut count = 0;
        for line in text.lines() {
            let fields: Vec<&str> = line.split('\t').collect();
            let [version, range, expected] = fields.as_slice() else { panic!("bad vector line {line:?}") };
            let range: String = serde_json::from_str(range).unwrap();
            let expected = match *expected {
                "true" => Some(true),
                "false" => Some(false),
                "invalid" => None,
                other => panic!("bad result {other:?}"),
            };
            let version = Version::parse(version).unwrap();
            assert_eq!(range_includes(&range, &version), expected, "{range:?} for {version:?}");
            count += 1;
        }
        assert_eq!(count, 92);
    }

    #[test]
    fn a_key_names_its_package() {
        assert_eq!(patch_key_includes("one", "one", "2.24.0"), Ok(true));
        assert_eq!(patch_key_includes("one@^2", "one", "2.24.0"), Ok(true));
        assert_eq!(patch_key_includes("one-x@^2", "one", "2.24.0"), Ok(false));
        assert_eq!(patch_key_includes("@scope/one@^2", "one", "2.24.0"), Ok(false));
        assert_eq!(patch_key_includes("@scope/one@^2", "@scope/one", "2.24.0"), Ok(true));
        assert!(patch_key_includes("one@x y", "one", "2.24.0").is_err());
    }
}
