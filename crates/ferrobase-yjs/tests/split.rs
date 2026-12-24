//! The dependency check of an update against a state vector (plan 2d-3 Task 10, L17; Task 7 fix round 6, M-1).
use ferrobase_yjs::{DocError, check_dependencies};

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
}

/// One struct of a hand-made update, as bytes.
fn encode_struct(found: Struct, out: &mut Vec<u8>) {
    match found {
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
