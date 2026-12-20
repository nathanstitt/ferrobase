//! The source maps of the native bundles and patches of a dev session, for `POST /symbolicate` (spec 17 of part 5e).
//!
//! The session keeps each map in memory and serves no map over HTTP: a map holds the source text of the app. A frame
//! of a stack names a file by a URL, so [`NativeMaps::for_frame`] finds the map from the URL and from the address of the
//! peer that sent the frame, and never reads a file.
use std::{
    collections::{HashMap, VecDeque},
    net::IpAddr,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};

use ferrobase_build::{Platform, dev::PAYLOAD_PATH};
use oxc_sourcemap::{OwnedSourceMap, Token};
use serde::{Deserialize, Serialize};
use tokio::sync::Semaphore;

use super::{
    frames::{KEPT_PATCHES, SourceLine, can_show_source},
    native::{is_bundle_path, query_platform},
    native_sockets::code_frame,
};

/// The bundle builds of one platform whose maps the session keeps.
pub const KEPT_BUNDLE_MAPS: usize = 4;

/// The most bytes of the body of `POST /symbolicate`.
pub const MAX_SYMBOLICATE_BODY: usize = 1024 * 1024;

/// The most frames of the stack of one request.
pub const MAX_STACK_FRAMES: usize = 500;

/// One frame of a stack, as React Native sends and reads it. A line counts from 1 and a column from 0.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StackFrame {
    /// The file: a URL of the bundle or of a patch, before the frame is mapped; the source name after it.
    pub file: Option<String>,
    /// The line, from 1.
    pub line_number: Option<u32>,
    /// The column, from 0.
    pub column: Option<u32>,
    /// The name of the function.
    pub method_name: Option<String>,
    /// True for a frame that LogBox hides in a collapsed list (a file of a package).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub collapse: Option<bool>,
}

/// The body of a request. Other keys (`extraData`) are ignored.
#[derive(Debug, Deserialize)]
pub struct SymbolicateRequest {
    /// The stack of the error.
    pub stack: Vec<StackFrame>,
}

/// The lines around the first mapped frame of the app.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CodeFrame {
    /// At most five lines of source, the line of the frame marked.
    pub content: String,
    /// The place of the frame.
    pub location: Location,
    /// The file, relative to the app.
    pub file_name: String,
}

/// A place in a source file.
#[derive(Debug, Serialize)]
pub struct Location {
    /// The line, from 1.
    pub row: u32,
    /// The column, from 0.
    pub column: u32,
}

/// The answer of `POST /symbolicate`.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SymbolicateAnswer {
    /// The frames of the request, each mapped when its file has a map.
    pub stack: Vec<StackFrame>,
    /// The code frame of the first mapped frame of a file of the app; `null` with none.
    pub code_frame: Option<CodeFrame>,
}

/// A map that the session keeps, with its parsed form: the parse and the lookup table of a map of many megabytes are
/// made one time, by the first request that needs them, and go with the map when the session drops it.
#[derive(Debug)]
pub struct KeptMap {
    text: Arc<str>,
    parsed: std::sync::OnceLock<Option<Arc<ParsedMap>>>,
    parses: AtomicUsize,
}

/// Two kept maps are equal when their texts are.
impl PartialEq for KeptMap {
    fn eq(&self, other: &KeptMap) -> bool {
        self.text == other.text
    }
}

impl KeptMap {
    /// A kept map of the JSON `text`, not parsed yet.
    #[must_use]
    pub fn new(text: Arc<str>) -> Arc<KeptMap> {
        Arc::new(KeptMap { text, parsed: std::sync::OnceLock::new(), parses: AtomicUsize::new(0) })
    }

    /// The JSON text of the map.
    #[must_use]
    pub fn text(&self) -> &Arc<str> {
        &self.text
    }

    /// The parsed map; `None` for a text that is no map. The text is parsed one time, also for concurrent callers.
    #[must_use]
    pub fn parsed(&self) -> Option<Arc<ParsedMap>> {
        self.parsed
            .get_or_init(|| {
                self.parses.fetch_add(1, Ordering::Relaxed);
                ParsedMap::parse(&self.text).map(Arc::new)
            })
            .clone()
    }

    /// How many times the text was parsed (a test reads it).
    #[must_use]
    pub fn parses(&self) -> usize {
        self.parses.load(Ordering::Relaxed)
    }
}

/// A source map with the index of its tokens by line of the generated text.
#[derive(Debug)]
pub struct ParsedMap {
    map: OwnedSourceMap,
    /// For each line of the generated text, the range of its tokens (by index; the tokens are in order).
    lines: Vec<(u32, u32)>,
}

impl ParsedMap {
    fn parse(text: &str) -> Option<ParsedMap> {
        let map = OwnedSourceMap::from_json_string(text).ok()?;
        let mut lines: Vec<(u32, u32)> = Vec::new();
        for (index, token) in map.get_tokens().enumerate() {
            let index = u32::try_from(index).ok()?;
            let line = usize::try_from(token.get_dst_line()).ok()?;
            if lines.len() <= line {
                lines.resize(line + 1, (index, index));
            }
            let (start, end) = lines.get_mut(line)?;
            if start == end {
                *start = index;
            }
            *end = index + 1;
        }
        Some(ParsedMap { map, lines })
    }

    /// The last token of `line` (from 0) that starts at or before `column`.
    fn lookup(&self, line: u32, column: u32) -> Option<Token> {
        let &(start, end) = self.lines.get(usize::try_from(line).ok()?)?;
        let (mut low, mut high) = (start, end);
        // The first token after `column`.
        while low < high {
            let middle = low + (high - low) / 2;
            if self.map.get_token(middle)?.get_dst_col() <= column {
                low = middle + 1;
            } else {
                high = middle;
            }
        }
        if low == start { None } else { self.map.get_token(low - 1) }
    }
}

/// One permit for each platform: two requests of one platform parse and look up one after the other, so a phone that
/// sends many stacks cannot hold many threads and many copies of a large map (Review 27).
#[derive(Debug, Clone)]
pub struct SymbolicateGates {
    ios: Arc<Semaphore>,
    android: Arc<Semaphore>,
}

impl Default for SymbolicateGates {
    fn default() -> Self {
        SymbolicateGates { ios: Arc::new(Semaphore::new(1)), android: Arc::new(Semaphore::new(1)) }
    }
}

impl SymbolicateGates {
    /// The gate of `platform`.
    #[must_use]
    pub fn of(&self, platform: Platform) -> Arc<Semaphore> {
        match platform {
            Platform::Ios => self.ios.clone(),
            _ => self.android.clone(),
        }
    }
}

/// Maps each frame for which `map_for` gives a map; each other frame comes back as it is. The source text of the code
/// frame comes from the map: no file is read.
#[must_use]
pub fn symbolicate(stack: Vec<StackFrame>, map_for: impl Fn(&str) -> Option<Arc<KeptMap>>) -> SymbolicateAnswer {
    // Each distinct map is looked up one time (a stack has many frames of one bundle).
    let mut kept: Vec<Arc<KeptMap>> = Vec::new();
    let mut index_of: Vec<Option<usize>> = Vec::with_capacity(stack.len());
    for frame in &stack {
        let map = frame.file.as_deref().and_then(&map_for);
        index_of.push(map.map(|map| match kept.iter().position(|known| Arc::ptr_eq(known, &map)) {
            Some(index) => index,
            None => {
                kept.push(map);
                kept.len() - 1
            }
        }));
    }
    let maps: Vec<Option<Arc<ParsedMap>>> = kept.iter().map(|map| map.parsed()).collect();
    let mut code_frame = None;
    let stack = stack
        .into_iter()
        .zip(index_of)
        .map(|(frame, index)| {
            let found = index.and_then(|index| maps.get(index)?.as_deref());
            let Some(place) = found.and_then(|map| original_place(map, &frame)) else { return frame };
            let collapse = place.source.split('/').any(|part| part == "node_modules");
            if code_frame.is_none() && !collapse && can_show_source(&place.source) {
                code_frame = place.code_frame();
            }
            StackFrame {
                file: Some(place.source),
                line_number: Some(place.line),
                column: Some(place.column),
                collapse: if collapse { Some(true) } else { frame.collapse },
                ..frame
            }
        })
        .collect();
    SymbolicateAnswer { stack, code_frame }
}

/// The source place of a frame, with the text of its source from the map.
struct Original {
    source: String,
    /// The line, from 1.
    line: u32,
    /// The column, from 0.
    column: u32,
    content: Option<String>,
}

impl Original {
    /// The code frame of this place, when the map has the text of the source and the text has the line.
    fn code_frame(&self) -> Option<CodeFrame> {
        let lines: Vec<SourceLine> = self
            .content
            .as_deref()?
            .lines()
            .enumerate()
            .map(|(index, text)| (index + 1, text))
            .filter(|(number, _)| (self.line as usize).saturating_sub(2) <= *number && *number <= self.line as usize + 2)
            .map(|(line, text)| SourceLine { line, text: text.to_string() })
            .collect();
        let content = code_frame(&lines, self.line, Some(self.column + 1));
        (!content.is_empty()).then(|| CodeFrame {
            content,
            location: Location { row: self.line, column: self.column },
            file_name: self.source.clone(),
        })
    }
}

/// The place in the source of the place that `frame` names in the generated text of `map`: `None` for a frame with no
/// place, a place that has no token, or a token that has no source.
fn original_place(parsed: &ParsedMap, frame: &StackFrame) -> Option<Original> {
    let line = frame.line_number?.checked_sub(1)?;
    let token = parsed.lookup(line, frame.column?)?;
    let id = token.get_source_id()?;
    Some(Original {
        source: parsed.map.get_source(id)?.to_string(),
        line: token.get_src_line() + 1,
        column: token.get_src_col(),
        content: parsed.map.get_source_content(id).map(ToString::to_string),
    })
}

/// What the session knows of the last bundle that a peer address loaded.
#[derive(Debug, Clone)]
struct Loaded {
    /// The `Host` of the request: the frames of that phone name the server with it.
    authority: String,
    /// The platform of the last bundle.
    last: Platform,
    /// The build of the last bundle of each platform.
    builds: HashMap<Platform, u64>,
}

/// The maps that the session keeps for `/symbolicate`.
#[derive(Debug, Default)]
pub struct NativeMaps {
    /// The maps of the last [`KEPT_BUNDLE_MAPS`] builds of each platform, the oldest first.
    bundles: HashMap<Platform, VecDeque<(u64, Arc<KeptMap>)>>,
    /// The kept patches of each platform (the payload path and its map), the oldest first.
    patches: HashMap<Platform, VecDeque<(String, Arc<KeptMap>)>>,
    /// The last bundle of each peer address.
    peers: HashMap<IpAddr, Loaded>,
}

impl NativeMaps {
    /// A bundle of `platform` and `build` was served to `peer`, which asked with the `Host` header `authority`. Keeps
    /// its map (at most [`KEPT_BUNDLE_MAPS`] builds for each platform) and the record `peer -> (platform, build)`.
    pub fn served(&mut self, peer: IpAddr, authority: &str, platform: Platform, build: u64, map: Arc<str>) {
        let kept = self.bundles.entry(platform).or_default();
        // Many peers load one build: its map is kept one time, with its parse.
        if !kept.iter().any(|(number, known)| *number == build && *known.text() == map) {
            kept.retain(|(number, _)| *number != build);
            kept.push_back((build, KeptMap::new(map)));
        }
        while kept.len() > KEPT_BUNDLE_MAPS {
            kept.pop_front();
        }
        let loaded = self.peers.entry(peer).or_insert_with(|| Loaded { authority: String::new(), last: platform, builds: HashMap::new() });
        loaded.authority = authority.to_ascii_lowercase();
        loaded.last = platform;
        loaded.builds.insert(platform, build);
    }

    /// A patch of the engine of `platform` was added: its payload path and its map (a ring of
    /// [`KEPT_PATCHES`] for each platform).
    pub fn patch(&mut self, platform: Platform, path: String, map: Arc<str>) {
        let kept = self.patches.entry(platform).or_default();
        kept.retain(|(kept_path, _)| *kept_path != path);
        kept.push_back((path, KeptMap::new(map)));
        while kept.len() > KEPT_PATCHES {
            kept.pop_front();
        }
    }

    /// The map for the `file` of a frame (a URL) that came from `peer`: a bundle URL gives the bundle that `peer` loaded
    /// last; a payload URL gives the patch. A text that is no URL of the server that `peer` asked has no map.
    #[must_use]
    pub fn for_frame(&self, peer: IpAddr, file: &str) -> Option<Arc<KeptMap>> {
        let loaded = self.peers.get(&peer)?;
        let url = Url::parse(file)?;
        if url.authority != loaded.authority {
            return None;
        }
        if url.path.starts_with(PAYLOAD_PATH) {
            return self.patches.values().flatten().find(|(path, _)| *path == url.path).map(|(_, map)| map.clone());
        }
        if !is_bundle_path(url.path) {
            return None;
        }
        let platform = match query_platform(Some(url.query)) {
            Some(Ok(platform)) => platform,
            Some(Err(_)) => return None,
            None => loaded.last,
        };
        let build = loaded.builds.get(&platform)?;
        self.bundles.get(&platform)?.iter().find(|(number, _)| number == build).map(|(_, map)| map.clone())
    }

    /// The platform of the last bundle that `peer` loaded: the gate of its request.
    #[must_use]
    pub fn last_platform(&self, peer: IpAddr) -> Option<Platform> {
        self.peers.get(&peer).map(|loaded| loaded.last)
    }

    /// A new engine of `platform`: its patches go.
    pub fn engine_closed(&mut self, platform: Platform) {
        self.patches.remove(&platform);
    }

    /// Each kept map of a bundle (the tests read them for the secret).
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn bundle_maps(&self) -> Vec<Arc<str>> {
        self.bundles.values().flatten().map(|(_, map)| map.text().clone()).collect()
    }

    /// How many times a kept map was parsed, all together (the tests read it).
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn parses(&self) -> usize {
        self.bundles
            .values()
            .flatten()
            .map(|(_, map)| map.parses())
            .chain(self.patches.values().flatten().map(|(_, map)| map.parses()))
            .sum()
    }

    /// Each kept map of a patch (the tests read them for the secret).
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn patch_maps(&self) -> Vec<Arc<str>> {
        self.patches.values().flatten().map(|(_, map)| map.text().clone()).collect()
    }
}

/// A frame's `file`, split into the parts that the lookup compares.
struct Url<'a> {
    /// The host and the port, in lower case, as the request had them in its `Host` header.
    authority: String,
    /// The path, with no query and no fragment.
    path: &'a str,
    /// The query. For the form of Hermes frames (`/index.bundle//&platform=ios`) the text after `//`.
    query: &'a str,
}

impl<'a> Url<'a> {
    /// `file` as an `http` or `https` URL with no user part; `None` for any other text.
    fn parse(file: &'a str) -> Option<Url<'a>> {
        let (scheme, rest) = file.split_once("://")?;
        if !scheme.eq_ignore_ascii_case("http") && !scheme.eq_ignore_ascii_case("https") {
            return None;
        }
        let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
        let (authority, rest) = rest.split_at(end);
        if authority.is_empty() || authority.contains('@') {
            return None;
        }
        let rest = rest.split_once('#').map_or(rest, |(before, _)| before);
        let (path, query) = match rest.split_once('?') {
            Some(parts) => parts,
            None => rest.split_once("//&").map_or((rest, ""), |(path, query)| (path, query)),
        };
        Some(Url { authority: authority.to_ascii_lowercase(), path, query })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HOST: &str = "127.0.0.1:8080";
    const BUNDLE: &str = "http://127.0.0.1:8080/index.bundle?platform=ios&dev=true&hot=false";

    fn peer(last: u8) -> IpAddr {
        IpAddr::from([10, 0, 0, last])
    }

    fn text(map: Option<Arc<KeptMap>>) -> Option<String> {
        map.map(|map| map.text().to_string())
    }

    const ONE_TOKEN: &str = r#"{"version":3,"sources":["app/x.tsx"],"sourcesContent":["a\n"],"names":[],"mappings":"AAAA"}"#;

    /// Review 27: the parse and the lookup table are made one time for a kept map, however many requests read it, also at
    /// the same time.
    #[test]
    fn a_kept_map_is_parsed_one_time() {
        let kept = KeptMap::new(Arc::from(ONE_TOKEN));
        std::thread::scope(|scope| {
            for _ in 0..8 {
                ferrobase_log::spawn_scoped(scope, || assert!(kept.parsed().is_some()));
            }
        });
        assert!(kept.parsed().is_some());
        assert_eq!(kept.parses(), 1);
        // A text that is no map is parsed one time too, and stays no map.
        let broken = KeptMap::new(Arc::from("not json"));
        assert!(broken.parsed().is_none() && broken.parsed().is_none());
        assert_eq!(broken.parses(), 1);
    }

    /// The map of a build that many peers load is kept one time, with its parse; another text for the same build
    /// replaces it.
    #[test]
    fn a_second_load_of_a_build_keeps_the_parse() {
        let mut maps = NativeMaps::default();
        maps.served(peer(1), HOST, Platform::Ios, 1, Arc::from(ONE_TOKEN));
        let first = maps.for_frame(peer(1), BUNDLE).unwrap();
        assert!(first.parsed().is_some());
        maps.served(peer(2), HOST, Platform::Ios, 1, Arc::from(ONE_TOKEN));
        let again = maps.for_frame(peer(2), BUNDLE).unwrap();
        assert!(Arc::ptr_eq(&first, &again));
        assert_eq!(again.parses(), 1);
        maps.served(peer(2), HOST, Platform::Ios, 1, Arc::from("another"));
        assert!(!Arc::ptr_eq(&first, &maps.for_frame(peer(2), BUNDLE).unwrap()));
    }

    /// Review 27: one permit for each platform, the same one for each request of the platform.
    #[test]
    fn the_gate_of_a_platform_has_one_permit() {
        let gates = SymbolicateGates::default();
        let ios = gates.of(Platform::Ios);
        assert!(Arc::ptr_eq(&ios, &gates.of(Platform::Ios)));
        assert!(!Arc::ptr_eq(&ios, &gates.of(Platform::Android)));
        let held = ios.clone().try_acquire_owned().unwrap();
        assert!(ios.clone().try_acquire_owned().is_err(), "a second request of the platform waits");
        assert!(gates.of(Platform::Android).try_acquire_owned().is_ok(), "the other platform does not wait");
        drop(held);
        assert!(ios.try_acquire_owned().is_ok());
    }

    #[test]
    fn the_fifth_build_drops_the_first() {
        let mut maps = NativeMaps::default();
        maps.served(peer(1), HOST, Platform::Ios, 1, Arc::from("map 1"));
        for build in 2..=4 {
            maps.served(peer(2), HOST, Platform::Ios, build, Arc::from(format!("map {build}")));
        }
        assert_eq!(text(maps.for_frame(peer(1), BUNDLE)), Some("map 1".into()), "four builds are kept");
        maps.served(peer(2), HOST, Platform::Ios, 5, Arc::from("map 5"));
        assert_eq!(text(maps.for_frame(peer(1), BUNDLE)), None, "the first build is dropped");
        assert_eq!(text(maps.for_frame(peer(2), BUNDLE)), Some("map 5".into()));
    }

    #[test]
    fn a_bundle_frame_uses_the_bundle_of_its_peer() {
        let mut maps = NativeMaps::default();
        maps.served(peer(1), HOST, Platform::Ios, 1, Arc::from("map of a"));
        maps.served(peer(2), HOST, Platform::Ios, 2, Arc::from("map of b"));
        assert_eq!(text(maps.for_frame(peer(1), BUNDLE)), Some("map of a".into()));
        assert_eq!(text(maps.for_frame(peer(2), BUNDLE)), Some("map of b".into()));
        // The later load of a peer wins.
        maps.served(peer(1), HOST, Platform::Ios, 3, Arc::from("map of a, later"));
        assert_eq!(text(maps.for_frame(peer(1), BUNDLE)), Some("map of a, later".into()));
        // The form of Hermes frames, with `//&` in place of `?`.
        let hermes = "http://127.0.0.1:8080/index.bundle//&platform=ios&dev=true";
        assert_eq!(text(maps.for_frame(peer(2), hermes)), Some("map of b".into()));
    }

    #[test]
    fn a_peer_with_two_platforms_gets_the_map_of_the_platform_of_the_url() {
        let mut maps = NativeMaps::default();
        maps.served(peer(1), HOST, Platform::Ios, 1, Arc::from("ios map"));
        maps.served(peer(1), HOST, Platform::Android, 1, Arc::from("android map"));
        assert_eq!(text(maps.for_frame(peer(1), "http://127.0.0.1:8080/index.bundle?platform=ios")), Some("ios map".into()));
        assert_eq!(text(maps.for_frame(peer(1), "http://127.0.0.1:8080/index.bundle?platform=android")), Some("android map".into()));
        // A URL with no platform: the last bundle of the peer.
        assert_eq!(text(maps.for_frame(peer(1), "http://127.0.0.1:8080/index.bundle")), Some("android map".into()));
    }

    #[test]
    fn a_peer_that_loaded_nothing_has_no_map() {
        let mut maps = NativeMaps::default();
        maps.served(peer(1), HOST, Platform::Ios, 1, Arc::from("map"));
        maps.patch(Platform::Ios, format!("{PAYLOAD_PATH}2/hmr_patch_1.js"), Arc::from("patch map"));
        assert_eq!(maps.for_frame(peer(9), BUNDLE), None);
        assert_eq!(maps.for_frame(peer(9), &format!("http://{HOST}{PAYLOAD_PATH}2/hmr_patch_1.js")), None);
    }

    #[test]
    fn a_payload_url_gives_its_patch() {
        let mut maps = NativeMaps::default();
        maps.served(peer(1), HOST, Platform::Ios, 1, Arc::from("map"));
        maps.patch(Platform::Ios, format!("{PAYLOAD_PATH}2/hmr_patch_1.js"), Arc::from("patch map"));
        let url = format!("http://{HOST}{PAYLOAD_PATH}2/hmr_patch_1.js");
        assert_eq!(text(maps.for_frame(peer(1), &url)), Some("patch map".into()));
        assert_eq!(text(maps.for_frame(peer(1), &format!("{url}?x=1"))), Some("patch map".into()));
    }

    #[test]
    fn a_payload_url_of_another_engine_has_no_map() {
        let mut maps = NativeMaps::default();
        maps.served(peer(1), HOST, Platform::Ios, 1, Arc::from("map"));
        maps.patch(Platform::Ios, format!("{PAYLOAD_PATH}2/hmr_patch_1.js"), Arc::from("patch map"));
        assert_eq!(maps.for_frame(peer(1), &format!("http://{HOST}{PAYLOAD_PATH}3/hmr_patch_1.js")), None);
        assert_eq!(maps.for_frame(peer(1), &format!("http://{HOST}{PAYLOAD_PATH}2/hmr_patch_2.js")), None);
        // A new engine of the platform: the patches of the old one go.
        maps.engine_closed(Platform::Ios);
        assert_eq!(maps.for_frame(peer(1), &format!("http://{HOST}{PAYLOAD_PATH}2/hmr_patch_1.js")), None);
        // The bundles stay.
        assert_eq!(text(maps.for_frame(peer(1), BUNDLE)), Some("map".into()));
    }

    #[test]
    fn the_patches_of_one_platform_are_a_ring() {
        let mut maps = NativeMaps::default();
        maps.served(peer(1), HOST, Platform::Ios, 1, Arc::from("map"));
        for n in 1..=KEPT_PATCHES + 1 {
            maps.patch(Platform::Ios, format!("{PAYLOAD_PATH}2/hmr_patch_{n}.js"), Arc::from(format!("patch {n}")));
        }
        assert_eq!(maps.for_frame(peer(1), &format!("http://{HOST}{PAYLOAD_PATH}2/hmr_patch_1.js")), None);
        let last = KEPT_PATCHES + 1;
        assert_eq!(
            text(maps.for_frame(peer(1), &format!("http://{HOST}{PAYLOAD_PATH}2/hmr_patch_{last}.js"))),
            Some(format!("patch {last}"))
        );
    }

    #[test]
    fn a_file_that_is_no_url_of_this_session_has_no_map() {
        let mut maps = NativeMaps::default();
        maps.served(peer(1), HOST, Platform::Ios, 1, Arc::from("map"));
        maps.patch(Platform::Ios, format!("{PAYLOAD_PATH}2/hmr_patch_1.js"), Arc::from("patch map"));
        // The control: the same path on the server that the peer asked has a map.
        assert!(maps.for_frame(peer(1), BUNDLE).is_some());
        for file in [
            "http://evil/index.bundle",
            "http://evil:8080/index.bundle",
            "http://user@127.0.0.1:8080/index.bundle",
            "file:///index.bundle",
            "/index.bundle",
            "/etc/passwd",
            "http://127.0.0.1:8080/etc/passwd",
            "http://127.0.0.1:8080/index.bundle.map",
            "http://127.0.0.1:8080/__ferrobase/dev/payload/2/../../../etc/passwd",
            "",
        ] {
            assert_eq!(maps.for_frame(peer(1), file), None, "{file:?}");
        }
    }
}
