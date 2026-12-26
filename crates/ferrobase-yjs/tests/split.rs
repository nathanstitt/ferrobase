//! The dependency check of an update against a state vector (plan 2d-3 Task 10, L17; Task 7 fix round 6, M-1), and the
//! split of a large update into slices in causal order (Task 15, L13 to L16; ruling 29).
use ferrobase_data::Extractor;
use ferrobase_yjs::{
    DocError, PRODUCTION_READ_LIMITS, SLICE_BYTES, UpdateScan, YDoc, apply_with_roots, check_dependencies, clocks_of, extract_text,
    scan_update, split_update,
};

use crate::record_tests::{var_string, var_uint};

/// The parent of a struct with no origin and no right origin.
#[derive(Clone, Copy)]
enum Parent {
    /// A root, by name.
    Root(&'static str),
    /// An item, by id.
    Item(u64, u64),
}

/// One struct of a hand-made update.
#[derive(Clone, Copy)]
enum Struct {
    /// A string item: its origin, its right origin, its parent (when it has neither), its text (ASCII).
    Text { origin: Option<(u64, u64)>, right: Option<(u64, u64)>, parent: Parent, text: &'static str },
    /// A Skip of `len` clocks.
    Skip(u64),
    /// A text type (an item whose content is a shared type) on the root `t`.
    Type,
}

/// One struct of a hand-made update, as bytes.
fn encode_struct(found: Struct, out: &mut Vec<u8>) {
    match found {
        Struct::Type => {
            out.push(7);
            var_uint(1, out);
            var_string("t", out);
            out.push(2);
        }
        Struct::Skip(len) => {
            out.push(10);
            var_uint(len, out);
        }
        Struct::Text { origin, right, parent, text } => {
            let mut info = 4u8;
            if origin.is_some() {
                info |= 0x80;
            }
            if right.is_some() {
                info |= 0x40;
            }
            out.push(info);
            for (client, clock) in [origin, right].into_iter().flatten() {
                var_uint(client, out);
                var_uint(clock, out);
            }
            if origin.is_none() && right.is_none() {
                match parent {
                    Parent::Root(name) => {
                        var_uint(1, out);
                        var_string(name, out);
                    }
                    Parent::Item(client, clock) => {
                        var_uint(0, out);
                        var_uint(client, out);
                        var_uint(clock, out);
                    }
                }
            }
            var_string(text, out);
        }
    }
}

/// A hand-made Update V1: the groups (client, start clock, structs) and the delete set (client, ranges).
fn update(groups: &[(u64, u64, Vec<Struct>)], deletes: &[(u64, Vec<(u64, u64)>)]) -> Vec<u8> {
    let mut out = Vec::new();
    var_uint(u64::try_from(groups.len()).unwrap_or_else(|e| panic!("{e}")), &mut out);
    for (client, clock, structs) in groups {
        var_uint(u64::try_from(structs.len()).unwrap_or_else(|e| panic!("{e}")), &mut out);
        var_uint(*client, &mut out);
        var_uint(*clock, &mut out);
        for found in structs {
            encode_struct(*found, &mut out);
        }
    }
    var_uint(u64::try_from(deletes.len()).unwrap_or_else(|e| panic!("{e}")), &mut out);
    for (client, ranges) in deletes {
        var_uint(*client, &mut out);
        var_uint(u64::try_from(ranges.len()).unwrap_or_else(|e| panic!("{e}")), &mut out);
        for (clock, len) in ranges {
            var_uint(*clock, &mut out);
            var_uint(*len, &mut out);
        }
    }
    out
}

/// A state vector of (client, clock) pairs.
fn state_vector(clocks: &[(u64, u64)]) -> Vec<u8> {
    let mut out = Vec::new();
    var_uint(u64::try_from(clocks.len()).unwrap_or_else(|e| panic!("{e}")), &mut out);
    for (client, clock) in clocks {
        var_uint(*client, &mut out);
        var_uint(*clock, &mut out);
    }
    out
}

/// A string item whose parent is the root `t`.
fn root_text(text: &'static str) -> Struct {
    Struct::Text { origin: None, right: None, parent: Parent::Root("t"), text }
}

/// The parts of the pass case, each of which a refusal changes: client 1 holds clocks 0 to 2 in the state; the update
/// has client 2 (`ab` on the root, then `c` with its origin in the update and its right origin in the state), client 3
/// (`x` with a parent id in the state, after a Skip of a clock that the state holds), and deletes of client 1 (in the
/// state) and of client 2 (in the update).
struct Case {
    origin: (u64, u64),
    right: (u64, u64),
    parent: (u64, u64),
    start_of_3: u64,
    /// The Skip at the start of the group of client 3, when it has one.
    skip_of_3: Option<u64>,
    delete_of_1: (u64, u64),
    extra: Vec<(u64, u64, Vec<Struct>)>,
}

impl Case {
    fn pass() -> Case {
        Case { origin: (2, 1), right: (1, 1), parent: (1, 2), start_of_3: 0, skip_of_3: Some(1), delete_of_1: (0, 1), extra: Vec::new() }
    }

    fn check(&self) -> Result<(), DocError> {
        let c = Struct::Text { origin: Some(self.origin), right: Some(self.right), parent: Parent::Root("t"), text: "c" };
        let x = Struct::Text { origin: None, right: None, parent: Parent::Item(self.parent.0, self.parent.1), text: "x" };
        let group_3: Vec<Struct> = self.skip_of_3.map(Struct::Skip).into_iter().chain([x]).collect();
        let mut groups = vec![(2, 0, vec![root_text("ab"), c]), (3, self.start_of_3, group_3)];
        groups.extend(self.extra.iter().cloned());
        let deletes = vec![(1, vec![self.delete_of_1]), (2, vec![(0, 2)])];
        // Client 3 holds clock 0 in the state: the Skip of the pass case is a gap that the state fills.
        check_dependencies(&update(&groups, &deletes), &state_vector(&[(1, 3), (3, 1)]))
    }
}

/// L17: an update whose origin, right origin, parent id and delete range are each in the update or in the state vector
/// passes; one refusal for each kind of dependency, and one for a loop.
#[test]
fn check_dependencies_reads_the_state_vector() {
    assert!(Case::pass().check().is_ok(), "the pass case");
    let refused = |case: Case, what: &str| {
        assert!(matches!(case.check(), Err(DocError::InvalidUpdate)), "{what}: not refused");
    };
    refused(Case { origin: (4, 0), ..Case::pass() }, "an origin in neither");
    refused(Case { right: (1, 7), ..Case::pass() }, "a right origin in neither");
    refused(Case { parent: (1, 9), ..Case::pass() }, "a parent id in neither");
    // Client 3 starts at clock 2 with no struct for clock 1, which the state does not hold.
    // The twin of the start: a group that starts at the clock of the state passes.
    assert!(Case { start_of_3: 1, skip_of_3: None, ..Case::pass() }.check().is_ok(), "a group at the clock of the state");
    refused(Case { start_of_3: 2, skip_of_3: None, ..Case::pass() }, "a group start past the clock with no Skip");
    // The Skip covers clocks 0 to 1; the state holds only clock 0, so the struct at clock 2 waits.
    refused(Case { skip_of_3: Some(2), ..Case::pass() }, "a Skip that a later struct needs");
    refused(Case { delete_of_1: (2, 5), ..Case::pass() }, "a delete range in neither");
    // Client 4 has its origin in client 5, and client 5 in client 4: neither can come first.
    let looped = vec![
        (4, 0, vec![Struct::Text { origin: Some((5, 0)), right: None, parent: Parent::Root("t"), text: "p" }]),
        (5, 0, vec![Struct::Text { origin: Some((4, 0)), right: None, parent: Parent::Root("t"), text: "q" }]),
    ];
    refused(Case { extra: looped, ..Case::pass() }, "a loop");
    // The twin of the loop: a chain with no loop passes.
    let chain = vec![
        (4, 0, vec![Struct::Text { origin: Some((5, 0)), right: None, parent: Parent::Root("t"), text: "p" }]),
        (5, 0, vec![root_text("q")]),
    ];
    assert!(Case { extra: chain, ..Case::pass() }.check().is_ok(), "a chain");
}

/// A text of `len` letters.
fn letters(len: usize) -> &'static str {
    Box::leak("a".repeat(len).into_boxed_str())
}

/// A string item with the origin `origin`.
fn after(origin: (u64, u64), text: &'static str) -> Struct {
    Struct::Text { origin: Some(origin), right: None, parent: Parent::Root("t"), text }
}

/// A chain of `count` string items of `len` letters of `client` from clock 0, each with its origin in the one before.
fn run_of(client: u64, count: u64, len: usize) -> (u64, u64, Vec<Struct>) {
    let text = letters(len);
    let step = u64::try_from(len).unwrap_or_else(|e| panic!("{e}"));
    let structs = (0..count).map(|k| if k == 0 { root_text(text) } else { after((client, k * step - 1), text) }).collect();
    (client, 0, structs)
}

/// The text of the root `t` and the state vector of a document that applies `updates` in order, each with no pending
/// content.
fn applied(updates: &[Vec<u8>]) -> (String, std::collections::BTreeMap<u64, u64>) {
    let doc = YDoc::new(1);
    for (index, update) in updates.iter().enumerate() {
        let scanned = doc.scan(update).unwrap_or_else(|e| panic!("slice {index}: {e:?}"));
        let done = apply_with_roots(&doc, &scanned).unwrap_or_else(|e| panic!("slice {index}: {e:?}"));
        assert!(!done.pending, "slice {index} leaves pending content");
    }
    let root = Extractor::parse("text:t").unwrap_or_else(|e| panic!("{e:?}"));
    let text = extract_text(&doc, &root).unwrap_or_else(|e| panic!("{e:?}"));
    let vector = doc.state_vector().unwrap_or_else(|e| panic!("{e:?}"));
    (text, clocks_of(&vector).unwrap_or_else(|e| panic!("{e:?}")))
}

fn scan(update: &[u8]) -> UpdateScan {
    scan_update(update, &PRODUCTION_READ_LIMITS).unwrap_or_else(|e| panic!("{e:?}"))
}

/// The slices of `whole` at `size`: each passes the scan, only the last has deletes, and in order they give the whole.
fn slices_of(whole: &[u8], size: usize) -> Vec<Vec<u8>> {
    let slices = split_update(whole, size, &state_vector(&[])).unwrap_or_else(|e| panic!("{e:?}"));
    assert!(!slices.is_empty());
    for (index, slice) in slices.iter().enumerate() {
        let deletes = scan(slice).deletes;
        assert!(index + 1 == slices.len() || deletes.is_empty(), "slice {index} has a delete set");
    }
    assert!(applied(&slices) == applied(&[whole.to_vec()]), "the slices do not give the whole");
    slices
}

fn lengths(slices: &[Vec<u8>]) -> Vec<usize> {
    slices.iter().map(Vec::len).collect()
}

/// L13: fixed updates give slices of at most the slice size that in order give the whole.
#[test]
fn split_slices_are_at_most_the_slice_size_and_give_the_whole() {
    assert_eq!(SLICE_BYTES, 262_144);
    // One client in one group: a slice starts in the middle of the group.
    let one = update(&[run_of(5, 100, 8_000)], &[]);
    // Many clients, each with an origin in a client that the wire puts after it, and a delete set.
    let mut groups: Vec<(u64, u64, Vec<Struct>)> = (0..30u64).map(|k| (40 - k, 0, vec![after((10, k * 5_000), letters(9_000))])).collect();
    groups.push(run_of(10, 30, 5_000));
    let many = update(&groups, &[(10, vec![(1, 3)]), (40, vec![(0, 2)])]);
    for whole in [&one, &many] {
        for size in [SLICE_BYTES, 65_536] {
            let slices = slices_of(whole, size);
            assert!(whole.len() <= size || slices.len() > 1, "{} bytes are one slice of {size}", whole.len());
            assert!(lengths(&slices).iter().all(|length| *length <= size), "{:?} of at most {size}", lengths(&slices));
        }
    }
    let small = update(&[run_of(5, 3, 100)], &[]);
    let at = |size: usize| split_update(&small, size, &state_vector(&[])).map(|slices| slices.len()).ok();
    assert_eq!(split_update(&small, SLICE_BYTES, &state_vector(&[])).ok(), Some(vec![small.clone()]));
    assert_eq!((at(small.len()), at(small.len() - 1)), (Some(1), Some(2)), "at the size and one byte over it");
}

/// L14: a struct or a delete set over the slice size is a slice alone.
#[test]
fn a_struct_or_delete_set_over_the_slice_size_is_a_slice_alone() {
    let big = 300 * 1024;
    let end = u64::try_from(big).unwrap_or_else(|e| panic!("{e}")) + 999;
    let structs = vec![root_text(letters(1_000)), after((5, 999), letters(big)), after((5, end), letters(1_000))];
    let slices = slices_of(&update(&[(5, 0, structs)], &[]), SLICE_BYTES);
    assert_eq!(slices.len(), 3, "{:?}", lengths(&slices));
    assert!(slices[1].len() > SLICE_BYTES && slices[0].len() <= SLICE_BYTES && slices[2].len() <= SLICE_BYTES);
    assert_eq!(scan(&slices[1]).structs, 1, "the large struct is alone");

    let ranges: Vec<(u64, u64)> = (0..80_000).map(|k| (2 * k, 1)).collect();
    let deletes = update(&[(5, 0, vec![root_text(letters(160_000))])], &[(5, ranges)]);
    let slices = slices_of(&deletes, SLICE_BYTES);
    assert_eq!(slices.len(), 2, "{:?}", lengths(&slices));
    assert!(slices[1].len() > SLICE_BYTES, "the delete set is large");
    assert_eq!(scan(&slices[1]).structs, 0, "the delete set is alone");
}

/// L15: bytes that are not an Update V1 are not split.
#[test]
fn a_bad_update_is_not_split() {
    let whole = update(&[run_of(5, 10, 100)], &[]);
    let v2 = [0, 0, 1, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0];
    for (bytes, what) in [(&whole[..whole.len() - 1], "truncated"), (&v2[..], "V2")] {
        for size in [SLICE_BYTES, 100] {
            let got = split_update(bytes, size, &state_vector(&[]));
            assert!(matches!(got, Err(DocError::InvalidUpdate)), "{what} at {size}: {:?}", got.map(|slices| slices.len()));
        }
    }
    assert!(split_update(&whole, 100, &state_vector(&[])).is_ok(), "the twin");
}

/// L16 (I2-R1): the struct that another struct needs is in an earlier slice, whatever the wire order.
#[test]
fn slices_are_in_causal_order() {
    let size = 65_536;
    let text = letters(40_000);
    // Client 9 is before client 3 in the wire; its struct needs the struct of client 3.
    let needs = [
        ("an origin", after((3, 0), text), vec![root_text(text)], vec![3]),
        (
            "a right origin",
            Struct::Text { origin: None, right: Some((3, 0)), parent: Parent::Root("t"), text },
            vec![root_text(text)],
            vec![3],
        ),
        (
            "a parent id",
            Struct::Text { origin: None, right: None, parent: Parent::Item(3, 0), text },
            vec![Struct::Type, root_text(text)],
            // The type is small: the struct that needs it fits in its slice.
            vec![9, 3],
        ),
    ];
    for (what, first, group, clients) in needs {
        let whole = update(&[(9, 0, vec![first]), (3, 0, group)], &[]);
        let slices = slices_of(&whole, size);
        assert_eq!(slices.len(), 2, "{what}: {:?}", lengths(&slices));
        assert_eq!(scan(&slices[0]).groups.iter().map(|group| group.0).collect::<Vec<_>>(), clients, "{what}: what is needed is first");
    }

    // The twin: the origin is in the state of the room, and no struct of the update holds it.
    let held = update(&[(9, 0, vec![after((3, 0), text), after((9, 39_999), text)])], &[]);
    let mut all = vec![update(&[(3, 0, vec![root_text("x")])], &[])];
    all.extend(split_update(&held, size, &state_vector(&[(3, 1)])).unwrap_or_else(|e| panic!("{e:?}")));
    assert_eq!(all.len(), 3);
    applied(&all);

    let refused = |whole: Vec<u8>, vector: &[u8], what: &str| {
        for size in [SLICE_BYTES, 100] {
            let got = split_update(&whole, size, vector);
            assert!(matches!(got, Err(DocError::InvalidUpdate)), "{what} at {size}: {:?}", got.map(|slices| slices.len()));
        }
    };
    let long = letters(200);
    let none = state_vector(&[]);
    refused(update(&[(9, 0, vec![after((3, 0), long)])], &[]), &none, "an origin in neither");
    refused(update(&[(9, 0, vec![root_text(long), Struct::Skip(2), root_text(long)])], &[]), &none, "a Skip");
    refused(update(&[(9, 5, vec![root_text(long)])], &[]), &state_vector(&[(9, 3)]), "a group start past the clock");
    refused(update(&[(9, 0, vec![root_text(long)])], &[(3, vec![(0, 1)])]), &none, "a delete range in neither");
    refused(update(&[(4, 0, vec![after((5, 0), long)]), (5, 0, vec![after((4, 0), long)])], &[]), &none, "a loop");
}
