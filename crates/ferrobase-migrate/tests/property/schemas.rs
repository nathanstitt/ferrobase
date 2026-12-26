//! Random schemas (A) and random edits of a schema (B = A plus edits).
//!
//! Names come from small pools, so that renames and re-adds collide and names are prefixes of each
//! other: collections `note`, `note_tags`, `a`, `a_b`, `ab`, `tags`; fields `a`, `a_b`, `ab`, `b`,
//! `b_c`, `c`, `tags`, `title`. Values come from pools of adversarial values (quotes, `;`, `--`,
//! newlines, non-ASCII, the edges of the int and date ranges, ints outside the date range, large and
//! tiny reals).
use std::collections::BTreeMap;

use ferrobase_data::{
    Analyzer, Collection, CollectionName, Field, FieldType, Index, OnDelete, PackageName, Rules, Schema, SearchIndex, Value,
};

use super::pick::Picker;

/// The package of the generated collections.
pub const PACKAGE: &str = "demo";
/// The short names of the collections.
pub const COLLECTIONS: [&str; 6] = ["note", "note_tags", "a", "a_b", "ab", "tags"];
/// The names of the fields.
pub const FIELDS: [&str; 8] = ["a", "a_b", "ab", "b", "b_c", "c", "tags", "title"];
/// The values that enums take.
pub const ENUM_VALUES: [&str; 8] = ["draft", "done", "it's", "a b", "x;--", "1", "2.5", "é"];
/// Text values.
pub const TEXTS: [&str; 16] =
    ["", "'", "\"", ";", "--", "\n", "é漢字", "a'b;--\"\n", "0", "12abc", " 7", "-3.5e2x", "1e400", "draft", "1", "2.5"];
/// The largest int: JavaScript's `Number.MAX_SAFE_INTEGER`; the smallest is its negative.
pub const MAX_INT: i64 = 9_007_199_254_740_991;
/// Integer values: the edges of the int range, and ints outside the date range, so that an edit of
/// an int to a date meets them.
pub const INTS: [i64; 8] = [0, 1, -1, MAX_INT, -MAX_INT, 9_000_000_000_000_000, -MAX_DATE - 1, 42];
/// Real values (no NaN, no infinity, no -0.0).
pub const REALS: [f64; 11] =
    [0.0, 0.1, -2.5, 1e300, -1e-300, 5e-324, 9_007_199_254_740_992.0, 1.000_000_000_000_000_2, 123_456_789.125, 2.5, 1.0];
/// The largest date: the range of a JavaScript `Date`.
pub const MAX_DATE: i64 = 8_640_000_000_000_000;
/// Date values.
pub const DATES: [i64; 4] = [0, -MAX_DATE, MAX_DATE, 1_700_000_000_000];
/// JSON texts, as rows hold them (with spaces, so that a copy must keep the exact text).
pub const JSONS: [&str; 8] =
    ["0", "\"x\"", "[1, 2.5, \"a\"]", "{\"a\": {\"b\": [true, false]}}", "\"it's\"", "null", "-1.5e10", "\"draft\""];

/// The package.
pub fn package() -> PackageName {
    PackageName::parse(PACKAGE).expect("package")
}

fn users() -> CollectionName {
    CollectionName::new(&PackageName::builtin(), "users").expect("users")
}

fn name(short: &str) -> CollectionName {
    CollectionName::new(&package(), short).expect("name")
}

fn id_field() -> Field {
    Field { field_type: FieldType::Text, required: true, default: None, read: None, write: None, derived: false, max_bytes: None }
}

/// The number of field kinds: text, int, real, bool, date, enum, json, relation.
pub const KINDS: usize = 8;

/// A random enum value list of one to four values, in random order.
fn enum_values(p: &mut Picker) -> Vec<String> {
    let count = 1 + p.below(4);
    let mut values: Vec<String> = Vec::new();
    while values.len() < count {
        let value = (*p.pick(&ENUM_VALUES)).to_string();
        if !values.contains(&value) {
            values.push(value);
        }
    }
    values
}

/// A random value of the type, never null: the default pools.
pub fn value_of(field_type: &FieldType, p: &mut Picker) -> Value {
    match field_type {
        FieldType::Text | FieldType::Relation { .. } => Value::Text((*p.pick(&TEXTS)).to_string()),
        FieldType::File(_) | FieldType::Yjs(_) => Value::Text(ferrobase_data::test_id("file")),
        FieldType::Int => Value::Int(*p.pick(&INTS)),
        FieldType::Real => Value::Real(*p.pick(&REALS)),
        FieldType::Bool => Value::Bool(p.chance(1, 2)),
        FieldType::Date => Value::Int(*p.pick(&DATES)),
        FieldType::Enum(values) => Value::Text(p.pick(values).clone()),
        FieldType::Json => {
            let text = loop {
                let text = *p.pick(&JSONS);
                if text != "null" {
                    break text;
                }
            };
            Value::Json(serde_json::from_str(text).expect("json"))
        }
    }
}

fn on_delete(p: &mut Picker, nullable: bool) -> OnDelete {
    match p.below(3) {
        0 => OnDelete::Restrict,
        1 => OnDelete::Cascade,
        _ if nullable => OnDelete::SetNull,
        _ => OnDelete::Restrict,
    }
}

/// A random field of the kind (`0..KINDS`); a relation targets one of `targets`.
pub fn field_of_kind(kind: usize, p: &mut Picker, targets: &[CollectionName]) -> Field {
    let field_type = match kind {
        0 => FieldType::Text,
        1 => FieldType::Int,
        2 => FieldType::Real,
        3 => FieldType::Bool,
        4 => FieldType::Date,
        5 => FieldType::Enum(enum_values(p)),
        6 => FieldType::Json,
        _ => FieldType::Relation { target: p.pick(targets).clone(), on_delete: OnDelete::Restrict },
    };
    let required = p.chance(1, 3);
    let relation = matches!(field_type, FieldType::Relation { .. });
    let default = (!relation && p.chance(1, 3)).then(|| value_of(&field_type, p));
    let mut field = Field { field_type, required, default, read: None, write: None, derived: false, max_bytes: None };
    if let FieldType::Relation { target, .. } = &field.field_type {
        field.field_type = FieldType::Relation { target: target.clone(), on_delete: on_delete(p, field.nullable()) };
    }
    field
}

/// The relation targets of a schema: its package collections and `users`.
fn targets(schema: &Schema) -> Vec<CollectionName> {
    schema.collections.keys().cloned().collect()
}

fn indexable(collection: &Collection) -> Vec<String> {
    collection.fields.iter().filter(|(n, f)| *n != "id" && f.field_type != FieldType::Json).map(|(n, _)| n.clone()).collect()
}

/// A random index of one or two fields of the collection, or `None` when it has no field to index
/// or the index exists.
fn random_index(collection: &Collection, p: &mut Picker) -> Option<Index> {
    let fields = indexable(collection);
    if fields.is_empty() {
        return None;
    }
    let mut chosen = vec![p.pick(&fields).clone()];
    if p.chance(1, 3) {
        let second = p.pick(&fields).clone();
        if !chosen.contains(&second) {
            chosen.push(second);
        }
    }
    let index = Index { fields: chosen, unique: p.chance(1, 2) };
    (!collection.indexes.iter().any(|i| i.fields == index.fields)).then_some(index)
}

/// The fields that a search index may hold: the `text` fields with no read rule (the rules of the
/// schema check of part 1d).
fn searchable(collection: &Collection) -> Vec<String> {
    collection
        .fields
        .iter()
        .filter(|(n, f)| *n != "id" && f.field_type == FieldType::Text && f.read.is_none())
        .map(|(n, _)| n.clone())
        .collect()
}

/// A random search index of the collection: 1 to 8 of its searchable fields, each one time, in random
/// order, a random analyzer and `prefix_index` (always false for `trigram`). `None` when the
/// collection has no searchable field.
fn random_search(collection: &Collection, p: &mut Picker) -> Option<SearchIndex> {
    let mut candidates = searchable(collection);
    if candidates.is_empty() {
        return None;
    }
    let count = 1 + p.below(candidates.len().min(8));
    let mut fields = Vec::new();
    while fields.len() < count {
        fields.push(candidates.remove(p.below(candidates.len())));
    }
    let analyzer = *p.pick(&[Analyzer::Words, Analyzer::English, Analyzer::Trigram]);
    let prefix_index = analyzer != Analyzer::Trigram && p.chance(1, 2);
    Some(SearchIndex { fields, analyzer, prefix_index })
}

/// Keeps the search index of each collection valid after an edit: a field that is gone or no longer
/// searchable leaves the index, and an index with no field is removed.
fn fix_search(schema: &mut Schema) {
    for collection in schema.collections.values_mut() {
        let allowed = searchable(collection);
        if let Some(search) = &mut collection.search {
            search.fields.retain(|field| allowed.contains(field));
            if search.fields.is_empty() {
                collection.search = None;
            }
        }
    }
}

fn random_collection(p: &mut Picker, targets: &[CollectionName], max_fields: usize) -> Collection {
    let mut fields = BTreeMap::from([("id".to_string(), id_field())]);
    let count = p.below(max_fields + 1);
    while fields.len() < count + 1 {
        let field_name = (*p.pick(&FIELDS)).to_string();
        if let std::collections::btree_map::Entry::Vacant(entry) = fields.entry(field_name) {
            let kind = p.below(KINDS);
            entry.insert(field_of_kind(kind, p, targets));
        }
    }
    let mut collection = Collection { fields, indexes: Vec::new(), rules: Rules::default(), search: None };
    for _ in 0..p.below(4) {
        if let Some(index) = random_index(&collection, p) {
            collection.indexes.push(index);
        }
    }
    if p.chance(1, 3) {
        collection.search = random_search(&collection, p);
    }
    collection
}

/// Schema A: `users` and `count` (1 to 4) collections of the package, from `seed`.
pub fn schema_a(count: usize, seed: u64) -> Schema {
    let mut p = Picker::new(seed);
    let mut shorts: Vec<&str> = Vec::new();
    while shorts.len() < count {
        let short = *p.pick(&COLLECTIONS);
        if !shorts.contains(&short) {
            shorts.push(short);
        }
    }
    let mut all: Vec<CollectionName> = shorts.iter().map(|s| name(s)).collect();
    all.push(users());
    let mut schema = Schema::default();
    schema.collections.insert(
        users(),
        Collection { fields: BTreeMap::from([("id".into(), id_field())]), indexes: Vec::new(), rules: Rules::default(), search: None },
    );
    for short in &shorts {
        schema.collections.insert(name(short), random_collection(&mut p, &all, 6));
    }
    // In half of the cases A has at least one collection with search, so that the edits of a search index
    // (removed, changed) have one to work on: the first collection of the package gets a text field when it
    // has none, and a random index.
    if p.chance(1, 2) && !schema.collections.values().any(|c| c.search.is_some()) {
        let first = name(shorts[0]);
        let collection = schema.collections.get_mut(&first).expect("the first collection");
        if searchable(collection).is_empty() {
            let field = FIELDS.iter().find(|f| !collection.fields.contains_key(**f)).expect("a free field name");
            collection.fields.insert((*field).to_string(), field_of_kind(0, &mut p, &all));
        }
        collection.search = random_search(collection, &mut p);
    }
    schema.validate().unwrap_or_else(|e| panic!("the strategy makes valid schemas: {e}"));
    schema
}

/// The collections of the package.
pub fn package_collections(schema: &Schema) -> Vec<CollectionName> {
    schema.collections.keys().filter(|n| n.package().is_some()).cloned().collect()
}

/// One random edit: its kind (`0..EDITS`) and the seed of its choices.
pub type EditSpec = (u8, u64);

/// The number of edit kinds: the fourteen of `apply_edit`, four more that repeat a type change
/// (twice), a change of `required` and a change of a default, the edits that the cast matrix and
/// the fills of values depend on, "search added or removed", and "search changed".
pub const EDITS: u8 = 20;

/// What one edit did, for the messages of a failure.
pub type EditNote = String;

fn pick_field(collection: &Collection, p: &mut Picker, filter: impl Fn(&Field) -> bool) -> Option<String> {
    let names: Vec<String> = collection.fields.iter().filter(|(n, f)| *n != "id" && filter(f)).map(|(n, _)| n.clone()).collect();
    (!names.is_empty()).then(|| p.pick(&names).clone())
}

fn free_field(collection: &Collection, p: &mut Picker) -> Option<String> {
    let names: Vec<&str> = FIELDS.iter().copied().filter(|n| !collection.fields.contains_key(*n)).collect();
    (!names.is_empty()).then(|| (*p.pick(&names)).to_string())
}

/// Makes a relation's delete action valid for its field (setNull needs a nullable field).
fn fix_on_delete(field: &mut Field) {
    let nullable = field.nullable();
    if let FieldType::Relation { on_delete, .. } = &mut field.field_type
        && *on_delete == OnDelete::SetNull
        && !nullable
    {
        *on_delete = OnDelete::Restrict;
    }
}

/// Applies one edit to a copy of `schema`. `None` when the edit does not apply or the result does not
/// pass `Schema::validate` (the edit is then skipped, not the case).
pub fn apply_edit(schema: &Schema, (kind, seed): EditSpec) -> Option<(Schema, EditNote)> {
    let kind = match kind {
        14 | 15 => 3,
        16 => 4,
        17 => 5,
        other => other,
    };
    let mut p = Picker::new(seed);
    let mut out = schema.clone();
    let mine = package_collections(&out);
    let all = targets(&out);
    if mine.is_empty() && kind != 11 {
        return None;
    }
    let chosen = if mine.is_empty() { None } else { Some(p.pick(&mine).clone()) };
    let note = match kind {
        // Add a field.
        0 => {
            let c = chosen?;
            let collection = out.collections.get_mut(&c)?;
            let field_name = free_field(collection, &mut p)?;
            let field = field_of_kind(p.below(KINDS), &mut p, &all);
            let note = format!("add {c}.{field_name}: {field:?}");
            collection.fields.insert(field_name, field);
            note
        }
        // Drop a field and the indexes that hold it.
        1 => {
            let c = chosen?;
            let collection = out.collections.get_mut(&c)?;
            let field_name = pick_field(collection, &mut p, |_| true)?;
            collection.fields.remove(&field_name);
            collection.indexes.retain(|i| !i.fields.contains(&field_name));
            format!("drop {c}.{field_name}")
        }
        // Rename a field; its indexes follow.
        2 => {
            let c = chosen?;
            let collection = out.collections.get_mut(&c)?;
            let old = pick_field(collection, &mut p, |_| true)?;
            let new = free_field(collection, &mut p)?;
            let field = collection.fields.remove(&old)?;
            collection.fields.insert(new.clone(), field);
            let search_fields = collection.search.iter_mut().flat_map(|search| search.fields.iter_mut());
            for f in collection.indexes.iter_mut().flat_map(|index| index.fields.iter_mut()).chain(search_fields) {
                if *f == old {
                    f.clone_from(&new);
                }
            }
            format!("rename {c}.{old} to {new}")
        }
        // Change a field's type (any pair); a json field leaves its indexes.
        3 => {
            let c = chosen?;
            let collection = out.collections.get_mut(&c)?;
            let field_name = pick_field(collection, &mut p, |_| true)?;
            let field = field_of_kind(p.below(KINDS), &mut p, &all);
            if field.field_type == FieldType::Json {
                collection.indexes.retain(|i| !i.fields.contains(&field_name));
            }
            let note = format!("retype {c}.{field_name}: {:?} to {field:?}", collection.fields[&field_name]);
            collection.fields.insert(field_name, field);
            note
        }
        // Toggle required.
        4 => {
            let c = chosen?;
            let collection = out.collections.get_mut(&c)?;
            let field_name = pick_field(collection, &mut p, |_| true)?;
            let field = collection.fields.get_mut(&field_name)?;
            field.required = !field.required;
            fix_on_delete(field);
            format!("required of {c}.{field_name} to {}", field.required)
        }
        // Add, change or remove a default.
        5 => {
            let c = chosen?;
            let collection = out.collections.get_mut(&c)?;
            let field_name = pick_field(collection, &mut p, |f| !matches!(f.field_type, FieldType::Relation { .. }))?;
            let field = collection.fields.get_mut(&field_name)?;
            field.default = if field.default.is_some() && p.chance(1, 2) { None } else { Some(value_of(&field.field_type, &mut p)) };
            format!("default of {c}.{field_name} to {:?}", field.default)
        }
        // Change enum values: add, remove, reorder or replace.
        6 => {
            let c = chosen?;
            let collection = out.collections.get_mut(&c)?;
            let field_name = pick_field(collection, &mut p, |f| matches!(f.field_type, FieldType::Enum(_)))?;
            let field = collection.fields.get_mut(&field_name)?;
            let FieldType::Enum(values) = &mut field.field_type else { return None };
            match p.below(4) {
                0 => values.push((*p.pick(&ENUM_VALUES)).to_string()),
                1 if values.len() > 1 => {
                    let at = p.below(values.len());
                    values.remove(at);
                }
                2 => values.reverse(),
                _ => {
                    let at = p.below(values.len());
                    values[at] = (*p.pick(&ENUM_VALUES)).to_string();
                }
            }
            let values = values.clone();
            if let Some(Value::Text(default)) = &field.default
                && !values.contains(default)
            {
                field.default = Some(Value::Text(values[0].clone()));
            }
            format!("enum values of {c}.{field_name} to {values:?}")
        }
        // Change a relation's target or its delete action.
        7 => {
            let c = chosen?;
            let collection = out.collections.get_mut(&c)?;
            let field_name = pick_field(collection, &mut p, |f| matches!(f.field_type, FieldType::Relation { .. }))?;
            let field = collection.fields.get_mut(&field_name)?;
            let nullable = field.nullable();
            let FieldType::Relation { target, on_delete: action } = &mut field.field_type else { return None };
            if p.chance(1, 2) {
                *target = p.pick(&all).clone();
            } else {
                *action = on_delete(&mut p, nullable);
            }
            format!("relation {c}.{field_name} to {:?}", field.field_type)
        }
        // Add an index.
        8 => {
            let c = chosen?;
            let collection = out.collections.get_mut(&c)?;
            let index = random_index(collection, &mut p)?;
            let note = format!("add index {c} {index:?}");
            collection.indexes.push(index);
            note
        }
        // Drop an index.
        9 => {
            let c = chosen?;
            let collection = out.collections.get_mut(&c)?;
            if collection.indexes.is_empty() {
                return None;
            }
            let at = p.below(collection.indexes.len());
            let index = collection.indexes.remove(at);
            format!("drop index {c} {index:?}")
        }
        // Make an index unique or not.
        10 => {
            let c = chosen?;
            let collection = out.collections.get_mut(&c)?;
            if collection.indexes.is_empty() {
                return None;
            }
            let at = p.below(collection.indexes.len());
            collection.indexes[at].unique = !collection.indexes[at].unique;
            format!("toggle unique {c} {:?}", collection.indexes[at])
        }
        // Add a collection.
        11 => {
            let free: Vec<&str> = COLLECTIONS.iter().copied().filter(|s| !out.collections.contains_key(&name(s))).collect();
            if free.is_empty() {
                return None;
            }
            let short = *p.pick(&free);
            let mut with_new = all.clone();
            with_new.push(name(short));
            let collection = random_collection(&mut p, &with_new, 4);
            out.collections.insert(name(short), collection);
            format!("add collection {short}")
        }
        // Drop a collection; the relations to it are dropped or retargeted by the same edit.
        12 => {
            let c = chosen?;
            out.collections.remove(&c);
            let rest = targets(&out);
            for collection in out.collections.values_mut() {
                let pointing: Vec<String> = collection
                    .fields
                    .iter()
                    .filter(|(_, f)| matches!(&f.field_type, FieldType::Relation { target, .. } if *target == c))
                    .map(|(n, _)| n.clone())
                    .collect();
                for field_name in pointing {
                    if p.chance(1, 2) {
                        collection.fields.remove(&field_name);
                        collection.indexes.retain(|i| !i.fields.contains(&field_name));
                    } else if let Some(FieldType::Relation { target, .. }) =
                        collection.fields.get_mut(&field_name).map(|f| &mut f.field_type)
                    {
                        *target = p.pick(&rest).clone();
                    }
                }
            }
            format!("drop collection {c}")
        }
        // Add a search index, or remove it.
        // Half of the time it adds (to a collection with no search and a searchable field), half of the time it
        // removes, when the package has such a collection; else the other one.
        18 => {
            let (with, without): (Vec<CollectionName>, Vec<CollectionName>) = mine
                .iter()
                .filter(|n| out.collections[*n].search.is_some() || !searchable(&out.collections[*n]).is_empty())
                .cloned()
                .partition(|n| out.collections[n].search.is_some());
            let c = match (with.is_empty(), without.is_empty()) {
                (true, true) => return None,
                (true, false) => p.pick(&without).clone(),
                (false, true) => p.pick(&with).clone(),
                (false, false) => {
                    let list = if p.chance(1, 2) { &without } else { &with };
                    p.pick(list).clone()
                }
            };
            let collection = out.collections.get_mut(&c)?;
            if collection.search.take().is_some() {
                format!("remove search of {c}")
            } else {
                collection.search = Some(random_search(collection, &mut p)?);
                format!("add search of {c}: {:?}", collection.search)
            }
        }
        // Change a search index: another list of fields, another analyzer, or another `prefix_index`.
        19 => {
            // A collection with search, when the package has one.
            let searched: Vec<CollectionName> = mine.iter().filter(|n| out.collections[*n].search.is_some()).cloned().collect();
            let c = if searched.is_empty() { chosen? } else { p.pick(&searched).clone() };
            let collection = out.collections.get_mut(&c)?;
            let old = collection.search.clone()?;
            let mut new = old.clone();
            match p.below(3) {
                0 => new.fields = random_search(collection, &mut p)?.fields,
                1 => {
                    let others: Vec<Analyzer> =
                        [Analyzer::Words, Analyzer::English, Analyzer::Trigram].into_iter().filter(|a| *a != old.analyzer).collect();
                    new.analyzer = *p.pick(&others);
                    new.prefix_index = new.analyzer != Analyzer::Trigram && new.prefix_index;
                }
                _ if old.analyzer == Analyzer::Trigram => return None,
                _ => new.prefix_index = !old.prefix_index,
            }
            if new == old {
                return None;
            }
            let note = format!("change search of {c}: {old:?} to {new:?}");
            collection.search = Some(new);
            note
        }
        // Rename a collection; the relations to it follow, also its own.
        _ => {
            let c = chosen?;
            let free: Vec<&str> = COLLECTIONS.iter().copied().filter(|s| !out.collections.contains_key(&name(s))).collect();
            if free.is_empty() {
                return None;
            }
            let new = name(p.pick(&free));
            let collection = out.collections.remove(&c)?;
            out.collections.insert(new.clone(), collection);
            for collection in out.collections.values_mut() {
                for field in collection.fields.values_mut() {
                    if let FieldType::Relation { target, .. } = &mut field.field_type
                        && *target == c
                    {
                        *target = new.clone();
                    }
                }
            }
            format!("rename collection {c} to {new}")
        }
    };
    fix_search(&mut out);
    out.validate().ok()?;
    (out != *schema).then_some((out, note))
}

/// Schema B: A with each edit that applies, one at a time; the notes of the edits that applied.
pub fn schema_b(a: &Schema, edits: &[EditSpec]) -> (Schema, Vec<EditNote>) {
    let mut b = a.clone();
    let mut notes = Vec::new();
    for edit in edits {
        if let Some((next, note)) = apply_edit(&b, *edit) {
            b = next;
            notes.push(note);
        }
    }
    (b, notes)
}
