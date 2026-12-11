//! The source maps of the native bundles and patches of a dev session, for `POST /symbolicate` (spec 17 of part 5e).
//!
//! The session keeps each map in memory and serves no map over HTTP: a map holds the source text of the app. A frame
//! of a stack names a file by a URL, so [`NativeMaps::for_frame`] finds the map from the URL and from the address of the
//! peer that sent the frame, and never reads a file.
use std::{
    collections::{HashMap, VecDeque},
    net::IpAddr,
    sync::Arc,
};

use ferrobase_build::{Platform, dev::PAYLOAD_PATH};
use oxc_sourcemap::SourceMap;
use serde::{Deserialize, Serialize};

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

/// Maps each frame for which `map_for` gives a map; each other frame comes back as it is. The source text of the code
/// frame comes from the map: no file is read.
#[must_use]
pub fn symbolicate(stack: Vec<StackFrame>, map_for: impl Fn(&str) -> Option<Arc<str>>) -> SymbolicateAnswer {
    // Each distinct map is read one time (a stack has many frames of one bundle).
    let mut texts: Vec<Arc<str>> = Vec::new();
    let mut index_of: Vec<Option<usize>> = Vec::with_capacity(stack.len());
    for frame in &stack {
        let text = frame.file.as_deref().and_then(&map_for);
        index_of.push(text.map(|text| match texts.iter().position(|known| Arc::ptr_eq(known, &text)) {
            Some(index) => index,
            None => {
                texts.push(text);
                texts.len() - 1
            }
        }));
    }
    let maps: Vec<Option<SourceMap<'_>>> = texts.iter().map(|text| SourceMap::from_json_string(text).ok()).collect();
    let tables: Vec<_> = maps.iter().map(|map| map.as_ref().map(SourceMap::generate_lookup_table)).collect();
    let mut code_frame = None;
    let stack = stack
        .into_iter()
        .zip(index_of)
        .map(|(frame, index)| {
            let found = index.and_then(|index| Some((maps[index].as_ref()?, tables[index].as_ref()?)));
            let Some(place) = found.and_then(|(map, table)| original_place(map, table, &frame)) else { return frame };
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
fn original_place(map: &SourceMap<'_>, table: &[&[oxc_sourcemap::Token]], frame: &StackFrame) -> Option<Original> {
    let line = frame.line_number?.checked_sub(1)?;
    let token = map.lookup_token(table, line, frame.column?)?;
    let id = token.get_source_id()?;
    Some(Original {
        source: map.get_source(id)?.to_string(),
        line: token.get_src_line() + 1,
        column: token.get_src_col(),
        content: map.get_source_content(id).map(ToString::to_string),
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
    bundles: HashMap<Platform, VecDeque<(u64, Arc<str>)>>,
    /// The kept patches of each platform (the payload path and its map), the oldest first.
    patches: HashMap<Platform, VecDeque<(String, Arc<str>)>>,
    /// The last bundle of each peer address.
    peers: HashMap<IpAddr, Loaded>,
}

impl NativeMaps {
    /// A bundle of `platform` and `build` was served to `peer`, which asked with the `Host` header `authority`. Keeps
    /// its map (at most [`KEPT_BUNDLE_MAPS`] builds for each platform) and the record `peer -> (platform, build)`.
    pub fn served(&mut self, peer: IpAddr, authority: &str, platform: Platform, build: u64, map: Arc<str>) {
        let kept = self.bundles.entry(platform).or_default();
        // Many peers load one build: its map is kept one time.
        kept.retain(|(number, _)| *number != build);
        kept.push_back((build, map));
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
        kept.push_back((path, map));
        while kept.len() > KEPT_PATCHES {
            kept.pop_front();
        }
    }

    /// The map for the `file` of a frame (a URL) that came from `peer`: a bundle URL gives the bundle that `peer` loaded
    /// last; a payload URL gives the patch. A text that is no URL of the server that `peer` asked has no map.
    #[must_use]
    pub fn for_frame(&self, peer: IpAddr, file: &str) -> Option<Arc<str>> {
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

    /// A new engine of `platform`: its patches go.
    pub fn engine_closed(&mut self, platform: Platform) {
        self.patches.remove(&platform);
    }

    /// Each kept map of a bundle (the tests read them for the secret).
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn bundle_maps(&self) -> Vec<Arc<str>> {
        self.bundles.values().flatten().map(|(_, map)| map.clone()).collect()
    }

    /// Each kept map of a patch (the tests read them for the secret).
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn patch_maps(&self) -> Vec<Arc<str>> {
        self.patches.values().flatten().map(|(_, map)| map.clone()).collect()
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

    fn text(map: Option<Arc<str>>) -> Option<String> {
        map.map(|map| map.to_string())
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
