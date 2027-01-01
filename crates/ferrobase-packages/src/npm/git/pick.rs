//! The pick of one commit from a ref advertisement. An error names only what the spec asked, never an advertised ref.

use std::cmp::Ordering;

use super::super::{NpmError, NpmRange, NpmVersion, clip};
use super::spec::STRANGER_REFS;
use super::{Advertisement, Committish, Selector, Sha40};

const HEADS: &str = "refs/heads/";
const TAGS: &str = "refs/tags/";

/// How the commit was found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PickedKind {
    /// The default branch: its name, or `HEAD` when the host names no branch.
    Default(String),
    /// A branch name, or the full name of a ref that is no branch and no tag.
    Branch(String),
    /// A tag name.
    Tag(String),
    /// The SHA of the spec.
    Sha,
    /// The highest version tag of a range.
    Semver {
        /// The tag name.
        tag: String,
        /// Its version.
        version: NpmVersion,
    },
}

/// One commit of a repo.
#[derive(Debug, Clone)]
pub struct Picked {
    /// The commit.
    pub sha: Sha40,
    /// How it was found.
    pub kind: PickedKind,
    /// Each `<code>: <text>`.
    pub warnings: Vec<String>,
}

impl Picked {
    fn new(sha: &Sha40, kind: PickedKind) -> Picked {
        Picked { sha: sha.clone(), kind, warnings: Vec::new() }
    }
}

/// The commit that `committish` asks of the refs of `adv`.
///
/// # Errors
/// `git_ref_not_found`, `git_ref_ambiguous`, `git_no_version`.
pub fn pick(adv: &Advertisement, committish: &Committish) -> Result<Picked, NpmError> {
    match &committish.selector {
        Selector::Default => pick_default(adv),
        Selector::Ref(name) => pick_ref(adv, name),
        Selector::Sha(sha) => Ok(pick_sha(adv, sha)),
        Selector::Semver(range) => pick_semver(adv, range),
    }
}

/// The commit of a ref: of an annotated tag, the commit that it names.
fn tip<'a>(adv: &'a Advertisement, name: &str) -> Option<&'a Sha40> {
    adv.peeled.get(name).or_else(|| adv.refs.get(name))
}

fn pick_default(adv: &Advertisement) -> Result<Picked, NpmError> {
    let name = adv.head.as_deref().unwrap_or("HEAD");
    let sha = tip(adv, name).ok_or_else(|| NpmError::new("git_ref_not_found", "the repo has no default branch; is it empty?"))?;
    let branch = name.strip_prefix(HEADS).unwrap_or(name);
    Ok(Picked::new(sha, PickedKind::Default(branch.to_owned())))
}

fn pick_ref(adv: &Advertisement, asked: &str) -> Result<Picked, NpmError> {
    // The grammar refuses these too; a `Selector` can be built without it.
    if STRANGER_REFS.iter().any(|prefix| asked.starts_with(prefix)) {
        return Err(NpmError::new("git_spec_unsupported", "a ref of the commits of other people is not supported"));
    }
    let names = if asked.starts_with("refs/") { vec![asked.to_owned()] } else { vec![format!("{HEADS}{asked}"), format!("{TAGS}{asked}")] };
    let mut found = names.iter().filter_map(|name| tip(adv, name).map(|sha| (name, sha)));
    let Some((name, sha)) = found.next() else {
        return Err(NpmError::new("git_ref_not_found", format!("the repo has no branch or tag \"{}\"", clip(asked))));
    };
    if found.next().is_some() {
        return Err(NpmError::new(
            "git_ref_ambiguous",
            format!("\"{}\" is a branch and a tag; name it as refs/heads/... or refs/tags/...", clip(asked)),
        ));
    }
    let kind = match name.strip_prefix(TAGS) {
        Some(tag) => PickedKind::Tag(tag.to_owned()),
        None => PickedKind::Branch(name.strip_prefix(HEADS).unwrap_or(name).to_owned()),
    };
    Ok(Picked::new(sha, kind))
}

/// A commit that no ref names is taken, with a warning: a forge can serve a commit of a fork under the URL of the repo.
fn pick_sha(adv: &Advertisement, sha: &Sha40) -> Picked {
    let mut picked = Picked::new(sha, PickedKind::Sha);
    // Only the commit of a branch or a tag counts: not a tag object (its peeled commit counts), not the tip of `HEAD`
    // alone, of a note ref or of the refs that hold the commits of other people.
    let commit_of = |name: &String| name.starts_with(HEADS) || (name.starts_with(TAGS) && !adv.peeled.contains_key(name));
    let peeled = adv.peeled.iter().filter(|(name, _)| name.starts_with(TAGS)).map(|(_, tip)| tip);
    let mut tips = adv.refs.iter().filter(|(name, _)| commit_of(name)).map(|(_, tip)| tip).chain(peeled);
    if !tips.any(|tip| tip == sha) {
        picked.warnings.push(format!(
            "git_sha_unadvertised: {} is the tip of no branch or tag; check that the commit is of this repo and not of a fork",
            sha.as_str()
        ));
    }
    picked
}

/// The version of a tag `v<semver>` or `<semver>`. The loose parser takes other leading characters, so a digit must
/// come first.
fn tag_version(tag: &str) -> Option<NpmVersion> {
    let text = tag.strip_prefix('v').unwrap_or(tag);
    if !text.starts_with(|first: char| first.is_ascii_digit()) {
        return None;
    }
    NpmVersion::parse(text).ok()
}

fn pick_semver(adv: &Advertisement, range: &NpmRange) -> Result<Picked, NpmError> {
    let mut best: Option<(NpmVersion, &str, &Sha40)> = None;
    let mut is_ambiguous = false;
    for name in adv.refs.keys() {
        let Some(tag) = name.strip_prefix(TAGS) else { continue };
        let Some(version) = tag_version(tag).filter(|version| range.satisfies(version)) else { continue };
        let Some(sha) = tip(adv, name) else { continue };
        match best.as_ref().map_or(Ordering::Greater, |(best, ..)| version.cmp(best)) {
            Ordering::Greater => {
                best = Some((version, tag, sha));
                is_ambiguous = false;
            }
            Ordering::Equal => is_ambiguous |= best.as_ref().is_some_and(|(.., best)| *best != sha),
            Ordering::Less => {}
        }
    }
    let Some((version, tag, sha)) = best else {
        return Err(NpmError::new("git_no_version", format!("no version tag of the repo fits \"{}\"", clip(range.as_str()))));
    };
    if is_ambiguous {
        // Not the version: its text is the tag name, which the host chose.
        return Err(NpmError::new(
            "git_ref_ambiguous",
            format!("two tags of the highest version that fits \"{}\" name two commits", clip(range.as_str())),
        ));
    }
    Ok(Picked::new(sha, PickedKind::Semver { tag: tag.to_owned(), version }))
}
