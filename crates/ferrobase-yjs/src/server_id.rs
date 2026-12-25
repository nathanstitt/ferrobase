//! The server client id of a database, and the raw wire scan of an Update V1 (ruling 9).
//!
//! The scan reads the bytes itself, by the normative grammar of the plan (Task 7, "The wire grammar that
//! `scan_update` reads"), with no engine decoder: no check of the room then depends on what an engine does with a
//! client id that JavaScript Yjs cannot read exactly. It refuses each byte on which the engines do not agree.

use crate::doc::DocError;
use crate::limits::ReadLimits;

/// The lowest server client id. JavaScript Yjs makes each client id with `random.uint32`, so each is below it.
pub const SERVER_ID_MIN: u64 = 1 << 32;

/// The end (not included) of the server range: JavaScript Yjs reads a client id as a number, exact below 2^53.
pub const SERVER_ID_END: u64 = 1 << 53;

/// The end (not included) of each clock, each length and each end clock: yrs keeps clocks as `u32`.
const CLOCK_END: u64 = 1 << 32;

/// The deepest nesting of an `Any` value (`any.rs` of yrs, and y-octo's `max_any_depth`).
const MAX_ANY_DEPTH: usize = 128;

/// The longest varint: 10 bytes hold 64 bits.
const MAX_VARINT_BYTES: usize = 10;

/// The info value of a GC struct.
const INFO_GC: u8 = 0;

/// The info value of a Skip struct.
const INFO_SKIP: u8 = 10;

/// The info bit of an origin.
const HAS_ORIGIN: u8 = 0x80;

/// The info bit of a right origin.
const HAS_RIGHT_ORIGIN: u8 = 0x40;

/// The info bit of a parentSub key.
const HAS_PARENT_SUB: u8 = 0x20;

/// The server client id of a database: `SERVER_ID_MIN + database_id % (SERVER_ID_END - SERVER_ID_MIN)`. A pure
/// function of the database id: no random input, no state.
#[must_use]
pub fn server_client_id(database_id: u64) -> u64 {
    SERVER_ID_MIN + database_id % (SERVER_ID_END - SERVER_ID_MIN)
}

/// What the raw wire scan of an Update V1 found. All client values are the full `u64` of the varint, below 2^53.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UpdateScan {
    /// Each run of structs that are not Skip, as (client, start clock, end clock), in wire order.
    pub groups: Vec<(u64, u64, u64)>,
    /// Each delete-set entry, as (client, ranges of (clock, len)), in wire order.
    pub deletes: Vec<(u64, Vec<(u64, u64)>)>,
    /// The number of structs of the update (each GC, Skip and item): the weight of its apply (ruling 32).
    pub structs: u64,
}

impl UpdateScan {
    /// The number of delete ranges of all clients. The apply weight of ruling 32 counts each at 48 bytes (fix rounds 3
    /// and 4, M3 and M-a: the scan and the delete set of the decode), so an update of many delete ranges and few structs
    /// does not weigh near 0.
    #[must_use]
    pub fn delete_ranges(&self) -> u64 {
        self.deletes.iter().map(|(_, ranges)| u64::try_from(ranges.len()).unwrap_or(u64::MAX)).fold(0, u64::saturating_add)
    }
}

/// An update with its own scan. Outside the crate only [`YDoc::scan`](crate::YDoc::scan) makes one, from the bytes and
/// with the document's own read limits, so the scan that [`apply_with_roots`](crate::apply_with_roots) reads is always
/// the scan of the bytes that it applies, under the limits of the document:
///
/// ```compile_fail,E0451
/// use ferrobase_yjs::{ScannedUpdate, UpdateScan};
/// // The fields are private: a scan of another update cannot be put with these bytes.
/// let mixed = ScannedUpdate { update: &[0, 0], scan: UpdateScan::default() };
/// ```
///
/// ```compile_fail,E0624
/// use ferrobase_yjs::{PRODUCTION_READ_LIMITS, ScannedUpdate};
/// // `new` is private to the crate: no caller scans with limits other than the document's (fix round 4, M-b).
/// let scanned = ScannedUpdate::new(&[0, 0], &PRODUCTION_READ_LIMITS);
/// ```
#[derive(Debug, Clone)]
pub struct ScannedUpdate<'a> {
    update: &'a [u8],
    scan: UpdateScan,
}

impl<'a> ScannedUpdate<'a> {
    /// Scans `update` with [`scan_update`] under `limits`.
    ///
    /// # Errors
    /// As [`scan_update`].
    pub(crate) fn new(update: &'a [u8], limits: &ReadLimits) -> Result<ScannedUpdate<'a>, DocError> {
        Ok(ScannedUpdate { update, scan: scan_update(update, limits)? })
    }

    /// The bytes of the update.
    #[must_use]
    pub fn bytes(&self) -> &'a [u8] {
        self.update
    }

    /// The scan of the bytes.
    #[must_use]
    pub fn scan(&self) -> &UpdateScan {
        &self.scan
    }
}

/// A reader of the bytes of an update. Each read refuses what the grammar refuses.
struct Wire<'a> {
    bytes: &'a [u8],
}

/// The refusal of the scan. It holds no content of the update.
fn invalid<T>() -> Result<T, DocError> {
    Err(DocError::InvalidUpdate)
}

impl<'a> Wire<'a> {
    fn byte(&mut self) -> Result<u8, DocError> {
        let (first, rest) = self.bytes.split_first().ok_or(DocError::InvalidUpdate)?;
        self.bytes = rest;
        Ok(*first)
    }

    /// An unsigned varint of lib0: at most 10 bytes, and its value fits in a `u64`.
    fn var_u64(&mut self) -> Result<u64, DocError> {
        let mut value = 0_u64;
        for index in 0..MAX_VARINT_BYTES {
            let byte = self.byte()?;
            // The 10th byte holds bit 63 only: a larger value, or a continue bit, does not fit in a u64.
            if index == MAX_VARINT_BYTES - 1 && byte > 1 {
                return invalid();
            }
            value |= u64::from(byte & 0x7f) << (7 * index);
            if byte & 0x80 == 0 {
                return Ok(value);
            }
        }
        invalid()
    }

    /// A signed varint of lib0 (the `Any` integer): at most 10 bytes. Only its length is needed.
    fn skip_var_int(&mut self) -> Result<(), DocError> {
        for _ in 0..MAX_VARINT_BYTES {
            if self.byte()? & 0x80 == 0 {
                return Ok(());
            }
        }
        invalid()
    }

    /// `length` bytes, when the input holds them.
    fn take(&mut self, length: u64) -> Result<&'a [u8], DocError> {
        let length = usize::try_from(length).map_err(|_| DocError::InvalidUpdate)?;
        if length > self.bytes.len() {
            return invalid();
        }
        let (taken, rest) = self.bytes.split_at(length);
        self.bytes = rest;
        Ok(taken)
    }

    /// A count of items that each take at least `min_bytes` bytes: refused when the rest of the input cannot hold
    /// them.
    fn count(&mut self, min_bytes: u64) -> Result<u64, DocError> {
        let count = self.var_u64()?;
        let remaining = u64::try_from(self.bytes.len()).map_err(|_| DocError::InvalidUpdate)?;
        if count.checked_mul(min_bytes).is_none_or(|needed| needed > remaining) {
            return invalid();
        }
        Ok(count)
    }

    /// A buffer: a varint length, then the bytes.
    fn buffer(&mut self) -> Result<&'a [u8], DocError> {
        let length = self.var_u64()?;
        self.take(length)
    }

    /// A string: a varint byte length, then that many bytes of valid UTF-8.
    fn string(&mut self) -> Result<&'a str, DocError> {
        std::str::from_utf8(self.buffer()?).map_err(|_| DocError::InvalidUpdate)
    }

    /// A client id: below 2^53, the end of the server range (JavaScript Yjs reads it exactly below it).
    fn client(&mut self) -> Result<u64, DocError> {
        let client = self.var_u64()?;
        if client >= SERVER_ID_END {
            return invalid();
        }
        Ok(client)
    }

    /// A clock or a length: below 2^32.
    fn clock(&mut self) -> Result<u64, DocError> {
        let clock = self.var_u64()?;
        if clock >= CLOCK_END {
            return invalid();
        }
        Ok(clock)
    }

    /// An id: a client and a clock.
    fn id(&mut self) -> Result<(u64, u64), DocError> {
        Ok((self.client()?, self.clock()?))
    }

    /// One `Any` value at nesting `depth`.
    fn any(&mut self, depth: usize) -> Result<(), DocError> {
        if depth > MAX_ANY_DEPTH {
            return invalid();
        }
        match self.byte()? {
            // undefined, null, false, true
            127 | 126 | 121 | 120 => Ok(()),
            125 => self.skip_var_int(),
            124 => self.take(4).map(|_| ()),
            123 | 122 => self.take(8).map(|_| ()),
            119 => self.string().map(|_| ()),
            118 => {
                // Each pair takes at least 2 bytes: an empty key and a one-byte value.
                for _ in 0..self.count(2)? {
                    self.string()?;
                    self.any(depth + 1)?;
                }
                Ok(())
            }
            117 => {
                for _ in 0..self.count(1)? {
                    self.any(depth + 1)?;
                }
                Ok(())
            }
            116 => self.buffer().map(|_| ()),
            _ => invalid(),
        }
    }

    /// The content of kind `kind`, and the clock length that it adds.
    fn content(&mut self, kind: u8) -> Result<u64, DocError> {
        match kind {
            1 => self.clock(),
            3 => self.buffer().map(|_| 1),
            4 => {
                let text = self.string()?;
                // The clock length of a string is its length in UTF-16 code units (`len_utf16`).
                u64::try_from(text.encode_utf16().count()).map_err(|_| DocError::InvalidUpdate)
            }
            5 => self.string().map(|_| 1),
            6 => {
                self.string()?;
                self.string().map(|_| 1)
            }
            7 => match self.byte()? {
                0 | 1 | 2 | 4 | 6 => Ok(1),
                3 => self.string().map(|_| 1),
                _ => invalid(),
            },
            8 => {
                let count = self.count(1)?;
                for _ in 0..count {
                    self.any(0)?;
                }
                Ok(count)
            }
            9 => {
                self.string()?;
                self.any(0)?;
                Ok(1)
            }
            // 2 JSON (the engines do not agree on its count), 0 and 10 with flags, 11-31.
            _ => invalid(),
        }
    }

    /// One struct: its clock length, whether it is a Skip, and the ids that it names.
    fn structure(&mut self) -> Result<WireStruct, DocError> {
        let info = self.byte()?;
        let kind = info & 0x1f;
        let mut found = WireStruct::default();
        if info == INFO_GC || info == INFO_SKIP {
            let length = self.clock()?;
            if length == 0 {
                return invalid();
            }
            found.length = length;
            found.skip = info == INFO_SKIP;
            return Ok(found);
        }
        // GC or Skip with a high bit, and the bit 0x10: the engines read these bytes in different ways.
        if kind == INFO_GC || kind == INFO_SKIP || info & 0x10 != 0 {
            return invalid();
        }
        if info & HAS_ORIGIN != 0 {
            found.origin = Some(self.id()?);
        }
        if info & HAS_RIGHT_ORIGIN != 0 {
            found.right_origin = Some(self.id()?);
        }
        if info & (HAS_ORIGIN | HAS_RIGHT_ORIGIN) == 0 {
            match self.var_u64()? {
                1 => {
                    self.string()?;
                }
                0 => found.parent = Some(self.id()?),
                _ => return invalid(),
            }
            if info & HAS_PARENT_SUB != 0 {
                self.string()?;
            }
        }
        found.length = self.content(kind)?;
        Ok(found)
    }
}

/// One struct of the wire, as [`read_update`] reads it: its clock length, whether it is a Skip, and the ids that it
/// names (the full raw values, each client below 2^53 and each clock below 2^32).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct WireStruct {
    /// The clock length.
    pub(crate) length: u64,
    /// True for a Skip struct (a gap of the update).
    pub(crate) skip: bool,
    /// The origin id, when the struct has one.
    pub(crate) origin: Option<(u64, u64)>,
    /// The right origin id, when the struct has one.
    pub(crate) right_origin: Option<(u64, u64)>,
    /// The parent id, when the parent is an item (not a root by name).
    pub(crate) parent: Option<(u64, u64)>,
    /// The place of the bytes of the struct in the update, as (first, end). Only [`read_update`] sets it.
    pub(crate) at: (usize, usize),
}

/// An Update V1, as [`read_update`] reads it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct WireUpdate {
    /// Each group: its client, its start clock and its structs, in wire order.
    pub(crate) groups: Vec<(u64, u64, Vec<WireStruct>)>,
    /// Each delete-set entry, as (client, ranges of (clock, len)), in wire order.
    pub(crate) deletes: Vec<(u64, Vec<(u64, u64)>)>,
    /// The place of the first byte of the delete set in the update.
    pub(crate) deletes_at: usize,
}

/// Reads the whole wire of `update` with the grammar of [`scan_update`], and keeps each struct with the ids that it
/// names (for `check_dependencies`). The counts are bounded by the size of the input, as in the scan.
///
/// # Errors
/// [`DocError::InvalidUpdate`] for each byte that [`scan_update`] refuses.
pub(crate) fn read_update(update: &[u8]) -> Result<WireUpdate, DocError> {
    let mut wire = Wire { bytes: update };
    let mut read = WireUpdate::default();
    let mut clients = std::collections::BTreeSet::new();
    for _ in 0..wire.count(3)? {
        let structs = wire.count(2)?;
        let client = wire.client()?;
        if !clients.insert(client) {
            return invalid();
        }
        let start = wire.clock()?;
        let mut clock = start;
        let mut group = Vec::new();
        for _ in 0..structs {
            let first = update.len() - wire.bytes.len();
            let mut found = wire.structure()?;
            found.at = (first, update.len() - wire.bytes.len());
            clock += found.length;
            if clock >= CLOCK_END {
                return invalid();
            }
            group.push(found);
        }
        read.groups.push((client, start, group));
    }
    read.deletes_at = update.len() - wire.bytes.len();
    for _ in 0..wire.count(2)? {
        let client = wire.client()?;
        let mut ranges = Vec::new();
        for _ in 0..wire.count(2)? {
            let clock = wire.clock()?;
            let length = wire.clock()?;
            if clock + length >= CLOCK_END {
                return invalid();
            }
            ranges.push((clock, length));
        }
        read.deletes.push((client, ranges));
    }
    if !wire.bytes.is_empty() {
        return invalid();
    }
    Ok(read)
}

/// The clock of each client of the state vector `state_vector` (lib0 v1), with the full `u64` of each client varint.
///
/// # Errors
/// [`DocError::InvalidUpdate`] when `state_vector` is not a valid state vector.
pub fn clocks_of(state_vector: &[u8]) -> Result<std::collections::BTreeMap<u64, u64>, DocError> {
    let mut wire = Wire { bytes: state_vector };
    let mut clocks = std::collections::BTreeMap::new();
    for _ in 0..wire.count(2)? {
        let client = wire.var_u64()?;
        let clock = wire.var_u64()?;
        clocks.insert(client, clock);
    }
    if !wire.bytes.is_empty() {
        return invalid();
    }
    Ok(clocks)
}

/// The state vector (lib0 v1) of the clock of each client in `clocks`: the count, then each (client, clock) pair.
#[must_use]
pub fn state_vector_of(clocks: &std::collections::BTreeMap<u64, u64>) -> Vec<u8> {
    let mut out = Vec::new();
    let mut put = |mut value: u64| {
        loop {
            let low = u8::try_from(value & 0x7f).unwrap_or(0);
            value >>= 7;
            if value == 0 {
                out.push(low);
                return;
            }
            out.push(low | 0x80);
        }
    };
    put(u64::try_from(clocks.len()).unwrap_or(u64::MAX));
    for (client, clock) in clocks {
        put(*client);
        put(*clock);
    }
    out
}

/// Reads the Update V1 wire of `update` itself, with no engine decoder (ruling 9), by the normative grammar of the
/// plan: the struct section and the delete set. It runs before each other decode of the update, so that no check
/// depends on what an engine decoder does with an id that JavaScript Yjs cannot read exactly.
///
/// # Errors
/// [`DocError::InvalidUpdate`] when any client-id varint (group, origin, right origin, parent id, delete set) is
/// [`SERVER_ID_END`] (2^53) or more, a clock, a length or an end clock is 2^32 or more, two groups have one client,
/// the wire is malformed or holds a byte that the grammar refuses, a count exceeds what the remaining input can hold,
/// bytes follow the delete set, or the update exceeds `limits`: more input bytes than `max_input_bytes`, more structs
/// of all groups than `max_structs`, more groups or more delete-set clients than `max_clients`, or more delete ranges
/// of all clients than `max_collection_entries`. Each count is checked before the scan holds the items that it counts.
pub fn scan_update(update: &[u8], limits: &ReadLimits) -> Result<UpdateScan, DocError> {
    if update.len() > limits.max_input_bytes {
        return invalid();
    }
    let limit = |value: usize| u64::try_from(value).unwrap_or(u64::MAX);
    let max_clients = limit(limits.max_clients);
    let mut wire = Wire { bytes: update };
    let mut scan = UpdateScan::default();
    let mut clients = std::collections::BTreeSet::new();
    // Each group takes at least 3 bytes: its struct count, its client and its clock.
    let groups = wire.count(3)?;
    if groups > max_clients {
        return invalid();
    }
    for _ in 0..groups {
        // Each struct takes at least 2 bytes: its info and its length or its first field.
        let structs = wire.count(2)?;
        if structs > limit(limits.max_structs).saturating_sub(scan.structs) {
            return invalid();
        }
        let client = wire.client()?;
        if !clients.insert(client) {
            return invalid();
        }
        let mut clock = wire.clock()?;
        let mut run: Option<u64> = None;
        for _ in 0..structs {
            let WireStruct { length, skip: is_skip, .. } = wire.structure()?;
            let end = clock + length;
            if end >= CLOCK_END {
                return invalid();
            }
            if is_skip {
                if let Some(start) = run.take() {
                    scan.groups.push((client, start, clock));
                }
            } else if run.is_none() {
                run = Some(clock);
            }
            clock = end;
        }
        if let Some(start) = run {
            scan.groups.push((client, start, clock));
        }
        scan.structs += structs;
    }
    // Each delete-set client takes at least 2 bytes, each range 2.
    let delete_clients = wire.count(2)?;
    if delete_clients > max_clients {
        return invalid();
    }
    let mut delete_ranges = 0u64;
    for _ in 0..delete_clients {
        let client = wire.client()?;
        let count = wire.count(2)?;
        if count > limit(limits.max_collection_entries).saturating_sub(delete_ranges) {
            return invalid();
        }
        delete_ranges += count;
        let mut ranges = Vec::new();
        for _ in 0..count {
            let clock = wire.clock()?;
            let length = wire.clock()?;
            if clock + length >= CLOCK_END {
                return invalid();
            }
            ranges.push((clock, length));
        }
        scan.deletes.push((client, ranges));
    }
    if !wire.bytes.is_empty() {
        return invalid();
    }
    Ok(scan)
}

/// The clock of `client_id` in the state vector `state_vector` (lib0 v1: a count, then (client, clock) pairs), read
/// with the full `u64` of each client varint; 0 when the client is not in it.
fn clock_of(state_vector: &[u8], client_id: u64) -> Result<u64, DocError> {
    let mut wire = Wire { bytes: state_vector };
    let mut found = 0;
    for _ in 0..wire.count(2)? {
        let client = wire.var_u64()?;
        let clock = wire.var_u64()?;
        if client == client_id {
            found = clock;
        }
    }
    if !wire.bytes.is_empty() {
        return invalid();
    }
    Ok(found)
}

/// True when `scan` has a run of client `client_id` whose end clock is more than the clock of `client_id` in
/// `state_vector` (a block that the document does not hold yet). Reads the groups only; the delete set has its own
/// check, [`has_new_deletes_of`]. Compares the full raw values of the scan, never an engine-decoded id.
///
/// # Errors
/// [`DocError::InvalidUpdate`] when `state_vector` is not a valid state vector.
pub fn has_new_blocks_of(state_vector: &[u8], scan: &UpdateScan, client_id: u64) -> Result<bool, DocError> {
    let held = clock_of(state_vector, client_id)?;
    Ok(scan.groups.iter().any(|(client, _, end)| *client == client_id && *end > held))
}

/// True when `scan` has a delete-set range of client `client_id` whose end (`clock + len`) is more than the clock of
/// `client_id` in `state_vector` (a delete of items that the document does not hold yet). A range inside the state (a
/// delete of held items) gives false. Reads the raw values of the scan only. The end is a saturating sum: an
/// [`UpdateScan`] that a caller builds by hand can hold any values, and an end past `u64::MAX` is still past the state.
///
/// # Errors
/// [`DocError::InvalidUpdate`] when `state_vector` is not a valid state vector.
pub fn has_new_deletes_of(state_vector: &[u8], scan: &UpdateScan, client_id: u64) -> Result<bool, DocError> {
    let held = clock_of(state_vector, client_id)?;
    Ok(scan
        .deletes
        .iter()
        .filter(|(client, _)| *client == client_id)
        .any(|(_, ranges)| ranges.iter().any(|(clock, length)| clock.saturating_add(*length) > held)))
}
