//! Property tests of the dependency order, with the fixed seed of ruling 22.

use std::collections::{BTreeMap, BTreeSet};

use ferrobase_data::PackageName;
use ferrobase_packages::manifest::{Capabilities, ClientParts, CompiledManifest, MANIFEST_FORMAT, ManifestCsp, PackageKind};
use ferrobase_packages::set::{check_set, dependency_order};
use ferrobase_packages::version::PackageVersion;
use proptest::prelude::*;
use proptest::test_runner::{Config, RngSeed};

const NODES: usize = 8;

fn config() -> ProptestConfig {
    ProptestConfig { cases: 512, rng_seed: RngSeed::Fixed(0x4a1), failure_persistence: None, ..Config::default() }
}

fn node(index: usize) -> String {
    format!("p{index}")
}

fn manifest(index: usize, peers: &BTreeSet<usize>) -> CompiledManifest {
    let mut peer_versions: BTreeMap<String, String> = peers.iter().map(|peer| (node(*peer), "^1".to_owned())).collect();
    peer_versions.insert("ferrobase".to_owned(), "*".to_owned());
    CompiledManifest {
        format_version: MANIFEST_FORMAT,
        kind: PackageKind::Js,
        name: node(index),
        version: "1.0.0".to_owned(),
        description: "a test package".to_owned(),
        peer_versions,
        optional_peers: Vec::new(),
        peer_sources: BTreeMap::new(),
        schema: None,
        migrations: None,
        server: None,
        seed: None,
        config: BTreeMap::new(),
        secrets: BTreeMap::new(),
        capabilities: Capabilities::default(),
        csp: ManifestCsp::default(),
        client: ClientParts::default(),
        native_modules: Vec::new(),
        route_memory_mb: None,
    }
}

/// The edges of node `i`: the nodes of a smaller index that the matrix row marks.
fn peers_of(matrix: &[Vec<bool>], count: usize) -> Vec<BTreeSet<usize>> {
    (0..count).map(|i| (0..i).filter(|j| matrix[i][*j]).collect()).collect()
}

/// A permutation of `0..count`: the indexes sorted by their key.
fn permutation(keys: &[u32], count: usize) -> Vec<usize> {
    let mut indexes: Vec<usize> = (0..count).collect();
    indexes.sort_by_key(|i| (keys[*i], *i));
    indexes
}

fn name(index: usize) -> PackageName {
    PackageName::parse(&node(index)).expect("name")
}

/// The smallest topological order by brute force: every order that puts a node after its peers, the least one. The names
/// `p0` to `p7` sort as their indexes.
fn smallest_order(peers: &[BTreeSet<usize>]) -> Vec<usize> {
    fn extend(peers: &[BTreeSet<usize>], placed: &mut Vec<usize>, best: &mut Option<Vec<usize>>) {
        if placed.len() == peers.len() {
            if best.as_ref().is_none_or(|current| *placed < *current) {
                *best = Some(placed.clone());
            }
            return;
        }
        for next in 0..peers.len() {
            if !placed.contains(&next) && peers[next].iter().all(|peer| placed.contains(peer)) {
                placed.push(next);
                extend(peers, placed, best);
                placed.pop();
            }
        }
    }
    let mut best = None;
    extend(peers, &mut Vec::new(), &mut best);
    best.unwrap_or_default()
}

proptest! {
    #![proptest_config(config())]

    /// P1: the order does not depend on the order of the slice, puts each node after its peers and holds each node once.
    #[test]
    fn p1_the_order_is_the_same_for_any_input_order(
        count in 1..=NODES,
        matrix in prop::collection::vec(prop::collection::vec(any::<bool>(), NODES), NODES),
        keys in prop::collection::vec(any::<u32>(), NODES),
    ) {
        let peers = peers_of(&matrix, count);
        let manifests: Vec<CompiledManifest> = (0..count).map(|i| manifest(i, &peers[i])).collect();
        let shuffled: Vec<CompiledManifest> = permutation(&keys, count).into_iter().map(|i| manifests[i].clone()).collect();
        let binary = PackageVersion::parse("0.0.1").expect("version");

        let first = check_set(&manifests, &binary).expect("no cycle");
        let second = check_set(&shuffled, &binary).expect("no cycle");
        prop_assert_eq!(&first, &second);

        prop_assert_eq!(first.len(), count);
        let position: BTreeMap<&PackageName, usize> = first.iter().enumerate().map(|(at, n)| (n, at)).collect();
        prop_assert_eq!(position.len(), count);
        for (i, set) in peers.iter().enumerate() {
            for peer in set {
                prop_assert!(position[&name(*peer)] < position[&name(i)]);
            }
        }

        // The order is the smallest topological order by name (ruling 11); six nodes keep the search small.
        if count <= 6 {
            let found: Vec<usize> = first.iter().map(|n| n.as_str()[1..].parse().expect("index")).collect();
            prop_assert_eq!(found, smallest_order(&peers));
        }
    }

    /// P2: one edge that closes a path makes a cycle, and each member of the cycle is on the path.
    #[test]
    fn p2_a_closed_path_is_a_cycle(
        mask in prop::collection::vec(any::<bool>(), NODES),
        matrix in prop::collection::vec(prop::collection::vec(any::<bool>(), NODES), NODES),
    ) {
        let path: Vec<usize> = (0..NODES).filter(|i| mask[*i]).collect();
        prop_assume!(path.len() >= 2);
        let mut peers = peers_of(&matrix, NODES);
        // Nodes that are not on the path point down only, and no node of the path points at them.
        for (at, node_index) in path.iter().enumerate() {
            peers[*node_index] = BTreeSet::new();
            if at > 0 {
                peers[*node_index].insert(path[at - 1]);
            }
        }
        peers[path[0]].insert(path[path.len() - 1]);
        let edges: BTreeMap<PackageName, BTreeSet<PackageName>> = peers
            .iter()
            .enumerate()
            .map(|(i, set)| (name(i), set.iter().map(|p| name(*p)).collect()))
            .collect();

        let cycle = dependency_order(&edges).expect_err("a cycle");
        prop_assert!(!cycle.is_empty());
        let on_path: BTreeSet<PackageName> = path.iter().map(|i| name(*i)).collect();
        prop_assert!(cycle.iter().all(|member| on_path.contains(member)));
        prop_assert!(cycle.windows(2).all(|pair| edges[&pair[0]].contains(&pair[1])));
        prop_assert!(edges[&cycle[cycle.len() - 1]].contains(&cycle[0]));
    }
}
