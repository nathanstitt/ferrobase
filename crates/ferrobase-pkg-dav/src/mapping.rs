//! The checked mapping of one pool generation (plan rulings 4, 9 and 11; spec 9.6). The first request of a generation
//! reads the three data registries, checks each `dav.files`, `dav.calendars` and `dav.addressbooks` entry against the
//! schema, leaves out each entry that fails (one `error` line `dav_mapping_invalid` for each, for the generation), and
//! watches the scope column of each valid entry: the folders of a file entry and the objects of a calendar entry and of
//! an address-book entry, in one call (plan dav-3 D6).

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use ferrobase_data::schema::Collection;
use ferrobase_data::{CollectionName, FieldType, PackageAccess, PackageName};
use ferrobase_js::RegistryValue;
use ferrobase_packages::package_data::PackageChanges;
use ferrobase_packages::package_data::{DataError, PackageData};
use ferrobase_packages::rust_package::{PackageContext, PackagePool, PoolKey};
use serde_json::Value;

use crate::auth::server_error;
use crate::caldav::entry::{CalendarEntryTyped, ParentMap, ParentMembers, check_calendar_entry};
use crate::carddav::entry::{BookEntryTyped, check_book_entry};
use crate::error::DavError;
use crate::registries::{ADDRESSBOOKS, CALENDARS, FILES};
use crate::state::DavState;

/// The address of the core collection of the users.
pub(crate) const USERS: &str = "users";

/// The entries that the current generation serves, and the aliases of their roots.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Mapping {
    /// The valid `dav.files` entries.
    pub files: Vec<FileEntry>,
    /// The valid `dav.calendars` entries, in registry order.
    pub calendars: Vec<Arc<CalendarEntryTyped>>,
    /// The valid `dav.addressbooks` entries, in registry order.
    pub books: Vec<Arc<BookEntryTyped>>,
    /// The aliases of the entries above, each one time (spec 10.3).
    pub aliases: Vec<String>,
}

impl Mapping {
    /// The file entry `name`.
    #[must_use]
    pub fn file(&self, name: &str) -> Option<&FileEntry> {
        self.files.iter().find(|entry| entry.name == name)
    }

    /// The calendar entry `name`.
    #[must_use]
    pub fn calendar(&self, name: &str) -> Option<&Arc<CalendarEntryTyped>> {
        self.calendars.iter().find(|entry| entry.name == name)
    }

    /// The address-book entry `name`.
    #[must_use]
    pub fn book(&self, name: &str) -> Option<&Arc<BookEntryTyped>> {
        self.books.iter().find(|entry| entry.name == name)
    }

    /// The roots of the DAV tree: `/dav` and each alias.
    #[must_use]
    pub fn roots(&self) -> Vec<String> {
        std::iter::once("/dav".to_string()).chain(self.aliases.iter().cloned()).collect()
    }
}

/// One checked `dav.files` entry (spec 9.4): the column names of its items collection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileEntry {
    /// The name of the entry: a segment of its paths.
    pub name: String,
    /// The package that gave the entry and that owns its collections.
    pub package: PackageName,
    /// The address of the items collection.
    pub items: String,
    /// The self relation to the folder; empty for a root item.
    pub parent: String,
    /// The text column of the name.
    pub name_field: String,
    /// The bool column that marks a folder.
    pub folder: String,
    /// The file column of the bytes.
    pub file: String,
    /// The relation to the owner (`users`).
    pub owner: String,
    /// The collection of the shares.
    pub members: Option<MembersOf>,
    /// The date column of a soft delete.
    pub deleted_at: Option<String>,
    /// The date column of the last change.
    pub modified: Option<String>,
    /// The most bytes of the file field, from its schema.
    pub file_max_bytes: Option<u64>,
    /// True when the schema deletes the rows below a deleted row (`onDelete: 'cascade'` on `parent`).
    pub parent_cascades: bool,
}

impl FileEntry {
    /// The columns that `dav` writes: a hook cannot set them (spec 9.5).
    #[must_use]
    pub fn mapped_columns(&self) -> BTreeSet<String> {
        let mut columns: BTreeSet<String> =
            ["id", &self.parent, &self.name_field, &self.folder, &self.file, &self.owner].into_iter().map(str::to_string).collect();
        columns.extend(self.deleted_at.iter().cloned());
        columns.extend(self.modified.iter().cloned());
        columns
    }
}

/// The shares of a file entry: a row names an item and a user.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MembersOf {
    /// The address of the collection.
    pub collection: String,
    /// The relation to the item.
    pub item: String,
    /// The relation to the user.
    pub user: String,
}

/// One `dav.calendars` entry as the package gave it; [`CalendarEntryTyped`] is its checked form.
#[derive(Debug, Clone, PartialEq)]
pub struct CalendarEntry {
    /// The name of the entry.
    pub name: String,
    /// The package that gave the entry.
    pub package: PackageName,
    /// The value that the package gave.
    pub raw: Value,
}

/// One `dav.addressbooks` entry as the package gave it; [`BookEntryTyped`] is its checked form.
#[derive(Debug, Clone, PartialEq)]
pub struct BookEntry {
    /// The name of the entry.
    pub name: String,
    /// The package that gave the entry.
    pub package: PackageName,
    /// The value that the package gave.
    pub raw: Value,
}

/// The kind of a field that an entry key needs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FieldKind {
    /// `text`.
    Text,
    /// `bool`.
    Bool,
    /// `date`.
    Date,
    /// `relation`.
    Relation,
    /// `file`.
    File,
    /// `text` or `enum`.
    TextOrEnum,
    /// `int`.
    Int,
}

impl FieldKind {
    fn accepts(self, field_type: &FieldType) -> bool {
        matches!(
            (self, field_type),
            (FieldKind::Text | FieldKind::TextOrEnum, FieldType::Text)
                | (FieldKind::TextOrEnum, FieldType::Enum(_))
                | (FieldKind::Int, FieldType::Int)
                | (FieldKind::Bool, FieldType::Bool)
                | (FieldKind::Date, FieldType::Date)
                | (FieldKind::Relation, FieldType::Relation { .. })
                | (FieldKind::File, FieldType::File(_))
        )
    }

    fn name(self) -> &'static str {
        match self {
            FieldKind::Text => "text",
            FieldKind::Bool => "bool",
            FieldKind::Date => "date",
            FieldKind::Relation => "relation",
            FieldKind::File => "file",
            FieldKind::TextOrEnum => "text or enum",
            FieldKind::Int => "int",
        }
    }
}

/// What an entry key needs of the column that it names: the key, the kinds that the field can have, and whether the
/// entry must name it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FieldWant {
    /// The key of the entry (for example `parent`).
    pub key: &'static str,
    /// The kinds that the field can have.
    pub kinds: &'static [FieldKind],
    /// True when the entry must name the column.
    pub required: bool,
}

/// The first fault of `want` (each item with the column that the entry names, `None` when it names none): the key and
/// the reason.
pub(crate) fn first_fault(def: &Collection, want: &[(FieldWant, Option<&str>)]) -> Option<(&'static str, String)> {
    for (field, column) in want {
        let Some(column) = column else {
            if field.required {
                return Some((field.key, "is missing".to_string()));
            }
            continue;
        };
        let Some(found) = def.fields.get(*column) else {
            return Some((field.key, format!("names the field {column}, which the collection does not have")));
        };
        if !field.kinds.iter().any(|kind| kind.accepts(&found.field_type)) {
            let kinds: Vec<&str> = field.kinds.iter().map(|kind| kind.name()).collect();
            return Some((field.key, format!("names the field {column} of type {}, not {}", found.field_type.name(), kinds.join(" or "))));
        }
        // DAV reads and writes the field as the user, and no user reads or writes a derived field (spec 10.1).
        if found.derived {
            return Some((field.key, format!("names the field {column}, which is derived: no user reads or writes it")));
        }
    }
    let (scope, Some(column)) = want.first()? else { return None };
    if !leads_index(def, column) {
        return Some((scope.key, format!("names the field {column}, which leads no index")));
    }
    None
}

/// True when an index of `def` has `column` as its first field.
fn leads_index(def: &Collection, column: &str) -> bool {
    def.indexes.iter().any(|index| index.fields.first().is_some_and(|first| first == column))
}

/// Spec 9.6: each field exists with its kind; the scope column (the first item of `want`) leads an index. An index that an
/// entry needs beyond the scope (dav-3: a unique index on (parent, href)) is a check of its own. The fault is
/// `<key>: <reason>`.
///
/// # Errors
/// The first fault, as above.
pub fn check_fields(def: &Collection, want: &[(FieldWant, Option<&str>)]) -> Result<(), String> {
    match first_fault(def, want) {
        Some((key, reason)) => Err(format!("{key}: {reason}")),
        None => Ok(()),
    }
}

/// An entry that is left out of the generation: its name, the key at fault and the reason.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Fault {
    registry: &'static str,
    entry: String,
    field: String,
    reason: String,
}

/// The parts that the check reads: the access of the pool and a handle to read a schema.
pub(crate) struct Reader<'a> {
    access: &'a PackageAccess,
    data: &'a PackageData,
}

/// A text at `path` of `value`.
pub(crate) fn text_at(value: &Value, path: &[&str]) -> Option<String> {
    path.iter().try_fold(value, |value, key| value.get(key)).and_then(Value::as_str).map(str::to_string)
}

const PARENT: FieldWant = FieldWant { key: "parent", kinds: &[FieldKind::Relation], required: true };
const NAME: FieldWant = FieldWant { key: "name", kinds: &[FieldKind::Text], required: true };
const FOLDER: FieldWant = FieldWant { key: "folder", kinds: &[FieldKind::Bool], required: true };
const FILE: FieldWant = FieldWant { key: "file", kinds: &[FieldKind::File], required: true };
const OWNER: FieldWant = FieldWant { key: "owner", kinds: &[FieldKind::Relation], required: true };
const DELETED_AT: FieldWant = FieldWant { key: "deletedAt", kinds: &[FieldKind::Date], required: false };
const MODIFIED: FieldWant = FieldWant { key: "modified", kinds: &[FieldKind::Date], required: false };
const ITEM: FieldWant = FieldWant { key: "members.item", kinds: &[FieldKind::Relation], required: true };
const MEMBER_USER: FieldWant = FieldWant { key: "members.user", kinds: &[FieldKind::Relation], required: true };

/// The target of the relation `column` of `def`.
pub(crate) fn target(def: &Collection, column: &str) -> Option<String> {
    match def.fields.get(column).map(|field| &field.field_type) {
        Some(FieldType::Relation { target, .. }) => Some(target.to_string()),
        _ => None,
    }
}

/// The want of the key `key` of an object entry (a calendar or an address-book entry).
pub(crate) const fn want(key: &'static str, kinds: &'static [FieldKind], required: bool) -> FieldWant {
    FieldWant { key, kinds, required }
}

/// A relation column.
pub(crate) const RELATION: &[FieldKind] = &[FieldKind::Relation];
/// A text column.
pub(crate) const TEXT: &[FieldKind] = &[FieldKind::Text];
/// A date column.
pub(crate) const DATE: &[FieldKind] = &[FieldKind::Date];
/// The column of an order: an integer or a text.
const ORDER: &[FieldKind] = &[FieldKind::Int, FieldKind::Text];

/// The first fault of the parent collection `def` of an object entry whose parent is `parent`: the kind of each column,
/// and `owner` a relation to `users`. A column that the entry does not map (an address book has no color, zone or
/// order) is not checked.
pub(crate) fn parent_fault(def: &Collection, parent: &ParentMap) -> Option<(&'static str, String)> {
    // The first item is the scope of `first_fault`; the parent collection has no scope column, so the owner (a relation
    // that the home reads by user) is the first item, and it leads an index.
    let wants = [
        (want("parent.owner", RELATION, true), Some(parent.owner.as_str())),
        (want("parent.name", TEXT, false), parent.name.as_deref()),
        (want("parent.description", TEXT, false), parent.description.as_deref()),
        (want("parent.color", TEXT, false), parent.color.as_deref()),
        (want("parent.timezone", TEXT, false), parent.timezone.as_deref()),
        (want("parent.order", ORDER, false), parent.order.as_deref()),
        (want("parent.deletedAt", DATE, false), parent.deleted_at.as_deref()),
    ];
    if let Some(fault) = first_fault(def, &wants) {
        return Some(fault);
    }
    if target(def, &parent.owner).as_deref() != Some(USERS) {
        return Some(("parent.owner", format!("names the field {}, which is not a relation to {USERS}", parent.owner)));
    }
    None
}

/// The first fault of the members collection `def` of an object entry: `user` a relation to `users` that leads an index
/// (the home reads the members of one user), `parent` a relation to the parent collection `parent`, `color` a text.
pub(crate) fn parent_members_fault(def: &Collection, parent: &str, members: &ParentMembers) -> Option<(&'static str, String)> {
    let wants = [
        (want("members.user", RELATION, true), Some(members.user.as_str())),
        (want("members.parent", RELATION, true), Some(members.parent.as_str())),
        (want("members.color", TEXT, false), members.color.as_deref()),
    ];
    if let Some(fault) = first_fault(def, &wants) {
        return Some(fault);
    }
    if target(def, &members.parent).as_deref() != Some(parent) {
        return Some(("members.parent", format!("names the field {}, which is not a relation to {parent}", members.parent)));
    }
    if target(def, &members.user).as_deref() != Some(USERS) {
        return Some(("members.user", format!("names the field {}, which is not a relation to {USERS}", members.user)));
    }
    None
}

/// True when `def` has an index whose fields are `fields` in their order, or (with `unique`) a unique index of these
/// fields in any order.
pub(crate) fn has_index(def: &Collection, fields: [&str; 2], unique: bool) -> bool {
    def.indexes.iter().any(|index| {
        let leads = index.fields.len() >= 2 && index.fields[0] == fields[0] && index.fields[1] == fields[1];
        let same = index.fields.len() == 2 && fields.iter().all(|field| index.fields.iter().any(|own| own == field));
        if unique { index.unique && same } else { leads }
    })
}

impl Reader<'_> {
    /// The definition of `address`, which `package` must own (ruling 11), or the reason that it fails.
    pub(crate) fn owned_collection(&self, address: &str, package: &PackageName) -> Result<Collection, String> {
        if let Some(reason) = owner_fault(self.access, address, package) {
            return Err(reason);
        }
        match self.data.collection_def(address) {
            Ok(Some(def)) => Ok(def),
            Ok(None) => Err("is not a collection of the schema".to_string()),
            Err(DataError::Address { .. }) => Err("is a collection that dav cannot address".to_string()),
            Err(error) => Err(format!("cannot be read: {}", error.code())),
        }
    }

    /// The checked file entry of `value`, or the key at fault and the reason.
    fn file_entry(&self, value: &RegistryValue) -> Result<FileEntry, (String, String)> {
        let mut entry = parse_file_value(value)?;
        let def = self.owned_collection(&entry.items, &entry.package).map_err(|reason| ("collection".to_string(), reason))?;
        if let Some((key, reason)) = items_fault(&def, &entry) {
            return Err((key.to_string(), reason));
        }
        if let Some(members) = &entry.members {
            let shares =
                self.owned_collection(&members.collection, &entry.package).map_err(|reason| ("members.collection".to_string(), reason))?;
            if let Some((key, reason)) = members_fault(&shares, &entry.items, members) {
                return Err((key.to_string(), reason));
            }
        }
        entry.file_max_bytes = match def.fields.get(&entry.file).map(|field| &field.field_type) {
            Some(FieldType::File(options)) => options.max_bytes,
            _ => None,
        };
        entry.parent_cascades = matches!(
            def.fields.get(&entry.parent).map(|field| &field.field_type),
            Some(FieldType::Relation { on_delete: ferrobase_data::schema::OnDelete::Cascade, .. })
        );
        Ok(entry)
    }
}

/// Why `package` does not own the collection `address` (ruling 11: the owner is `PackageAccess::owner_of` of its table);
/// `None` when it owns it.
fn owner_fault(access: &PackageAccess, address: &str, package: &PackageName) -> Option<String> {
    let Ok(name) = CollectionName::parse(address) else { return Some("is not the address of a collection".to_string()) };
    match access.owner_of(&name.table()) {
        Some(owner) if owner == package => None,
        Some(owner) => Some(format!("is owned by the package {owner}, not by {package}, which gave the entry")),
        None => Some(format!("is not owned by {package}, which gave the entry")),
    }
}

/// The column names of a `dav.files` value, before the check of the schema. The shape check of the registry made each
/// required key a text, so a missing key here is a fault of that check.
fn parse_file_value(value: &RegistryValue) -> Result<FileEntry, (String, String)> {
    let at = |path: &[&str]| text_at(&value.value, path);
    let need = |key: &str, path: &[&str]| at(path).ok_or_else(|| (key.to_string(), "is missing".to_string()));
    let members = match value.value.get("items").and_then(|items| items.get("members")) {
        None => None,
        Some(_) => Some(MembersOf {
            collection: need("members.collection", &["items", "members", "collection"])?,
            item: need("members.item", &["items", "members", "item"])?,
            user: need("members.user", &["items", "members", "user"])?,
        }),
    };
    Ok(FileEntry {
        name: need("name", &["name"])?,
        package: value.package.clone(),
        items: need("collection", &["items", "collection"])?,
        parent: need("parent", &["items", "parent"])?,
        name_field: need("name", &["items", "name"])?,
        folder: need("folder", &["items", "folder"])?,
        file: need("file", &["items", "file"])?,
        owner: need("owner", &["items", "owner"])?,
        members,
        deleted_at: at(&["items", "deletedAt"]),
        modified: at(&["items", "modified"]),
        file_max_bytes: None,
        parent_cascades: false,
    })
}

/// The first fault of the items collection `def` of `entry` (spec 9.6): each column has its kind, `parent` leads an
/// index and is a relation to the items collection, and `owner` is a relation to `users`.
fn items_fault(def: &Collection, entry: &FileEntry) -> Option<(&'static str, String)> {
    let want = [
        (PARENT, Some(entry.parent.as_str())),
        (NAME, Some(entry.name_field.as_str())),
        (FOLDER, Some(entry.folder.as_str())),
        (FILE, Some(entry.file.as_str())),
        (OWNER, Some(entry.owner.as_str())),
        (DELETED_AT, entry.deleted_at.as_deref()),
        (MODIFIED, entry.modified.as_deref()),
    ];
    if let Some(fault) = first_fault(def, &want) {
        return Some(fault);
    }
    if target(def, &entry.parent).as_deref() != Some(entry.items.as_str()) {
        return Some(("parent", format!("names the field {}, which is not a relation to {}", entry.parent, entry.items)));
    }
    if target(def, &entry.owner).as_deref() != Some(USERS) {
        return Some(("owner", format!("names the field {}, which is not a relation to {USERS}", entry.owner)));
    }
    None
}

/// The first fault of the shares collection `def` of an entry whose items collection is `items`: `user` is a relation to
/// `users` and leads an index (the resolver reads the shares of a user), and `item` is a relation to `items`.
fn members_fault(def: &Collection, items: &str, members: &MembersOf) -> Option<(&'static str, String)> {
    if let Some(fault) = first_fault(def, &[(MEMBER_USER, Some(members.user.as_str())), (ITEM, Some(members.item.as_str()))]) {
        return Some(fault);
    }
    if target(def, &members.item).as_deref() != Some(items) {
        return Some(("members.item", format!("names the field {}, which is not a relation to {items}", members.item)));
    }
    if target(def, &members.user).as_deref() != Some(USERS) {
        return Some(("members.user", format!("names the field {}, which is not a relation to {USERS}", members.user)));
    }
    None
}

/// The values of `registry`, each with its name. Two values of one name: both are left out, each with a fault.
fn named_values(pool: &PackagePool, registry: &'static str, faults: &mut Vec<Fault>) -> Vec<(String, RegistryValue)> {
    let values = match pool.registry_data(registry) {
        Ok(values) => values,
        Err(error) => {
            tracing::error!(event = "dav_registry_unread", registry, error = %error, "the registry cannot be read; it gives no entry");
            return Vec::new();
        }
    };
    without_twins(registry, values, faults)
}

/// `values` with their names, without each value whose name another value has too (one fault for each value left out).
fn without_twins(registry: &'static str, values: Vec<RegistryValue>, faults: &mut Vec<Fault>) -> Vec<(String, RegistryValue)> {
    let named: Vec<(String, RegistryValue)> =
        values.into_iter().map(|value| (text_at(&value.value, &["name"]).unwrap_or_default(), value)).collect();
    let mut counts: BTreeMap<&str, usize> = BTreeMap::new();
    for (name, _) in &named {
        *counts.entry(name.as_str()).or_default() += 1;
    }
    let twice: BTreeSet<String> = counts.into_iter().filter(|(_, count)| *count > 1).map(|(name, _)| name.to_string()).collect();
    named
        .into_iter()
        .filter(|(name, _)| {
            let unique = !twice.contains(name);
            if !unique {
                faults.push(Fault {
                    registry,
                    entry: name.clone(),
                    field: "name".to_string(),
                    reason: format!("two entries of {registry} have this name"),
                });
            }
            unique
        })
        .collect()
}

/// The aliases of a registry value.
fn aliases_of(value: &Value) -> Vec<String> {
    value.get("aliases").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str).map(str::to_string).collect()
}

/// One watch of a valid entry (D6): its registry and its name, the key of its scope column, and the watch.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Watched {
    registry: &'static str,
    entry: String,
    field: &'static str,
    collection: String,
    column: String,
}

/// Watches the scope column of each item of `items` (the folders of the file entries and the objects of the calendar and
/// address-book entries) in one call: the call replaces each watch of the package, all or nothing, so a second call for one registry
/// would remove the watches of the other. When the call is refused, a call for each item finds the refused ones, and a
/// last call watches the others. Gives the (registry, entry) of each refused item, with a fault for each.
fn watch(changes: &PackageChanges, items: &[Watched], retention: Duration, faults: &mut Vec<Fault>) -> BTreeSet<(&'static str, String)> {
    let watch_of = |item: &Watched| (item.collection.clone(), item.column.clone(), retention);
    let mut refused = BTreeSet::new();
    if changes.watch(items.iter().map(watch_of).collect()).is_ok() {
        return refused;
    }
    let mut kept = Vec::new();
    for item in items {
        match changes.watch(vec![watch_of(item)]) {
            Ok(()) => kept.push(watch_of(item)),
            Err(error) => {
                refused.insert((item.registry, item.entry.clone()));
                faults.push(Fault {
                    registry: item.registry,
                    entry: item.entry.clone(),
                    field: item.field.to_string(),
                    reason: format!("the watch of the scope column was refused: {error}"),
                });
            }
        }
    }
    if let Err(error) = changes.watch(kept) {
        tracing::error!(event = "dav_watch_failed", error = %error, "the watch of the valid entries failed");
    }
    refused
}

/// The fault of the entry `entry` of `registry` from the fault text `<key>: <reason>` of its check.
fn entry_fault(registry: &'static str, entry: String, fault: &str) -> Fault {
    let (field, reason) = fault.split_once(": ").map_or((fault, ""), |(field, reason)| (field, reason));
    Fault { registry, entry, field: field.to_string(), reason: reason.to_string() }
}

/// The mapping of the generation of `pool` and the faults of the entries that it leaves out. It blocks.
fn build(pool: &PackagePool, data: &PackageData, changes: Option<&PackageChanges>, retention: Duration) -> (Mapping, Vec<Fault>) {
    let mut faults = Vec::new();
    let access = pool.access();
    let reader = Reader { access: &access, data };
    let mut valid = Vec::new();
    for (name, value) in named_values(pool, FILES.name, &mut faults) {
        match reader.file_entry(&value) {
            Ok(entry) => valid.push((entry, aliases_of(&value.value))),
            Err((field, reason)) => faults.push(Fault { registry: FILES.name, entry: name, field, reason }),
        }
    }
    let mut calendars = Vec::new();
    for (name, value) in named_values(pool, CALENDARS.name, &mut faults) {
        let raw = CalendarEntry { name: name.clone(), package: value.package, raw: value.value };
        match check_calendar_entry(&raw, &reader) {
            Ok(entry) => calendars.push(Arc::new(entry)),
            Err(fault) => faults.push(entry_fault(CALENDARS.name, name, &fault)),
        }
    }
    let mut books = Vec::new();
    for (name, value) in named_values(pool, ADDRESSBOOKS.name, &mut faults) {
        let raw = BookEntry { name: name.clone(), package: value.package, raw: value.value };
        match check_book_entry(&raw, &reader) {
            Ok(entry) => books.push(Arc::new(entry)),
            Err(fault) => faults.push(entry_fault(ADDRESSBOOKS.name, name, &fault)),
        }
    }
    if let Some(changes) = changes {
        let files = valid.iter().map(|(entry, _)| Watched {
            registry: FILES.name,
            entry: entry.name.clone(),
            field: "parent",
            collection: entry.items.clone(),
            column: entry.parent.clone(),
        });
        let objects = calendars.iter().map(|entry| Watched {
            registry: CALENDARS.name,
            entry: entry.name.clone(),
            field: "objects.parent",
            collection: entry.objects.collection.clone(),
            column: entry.objects.parent.clone(),
        });
        let cards = books.iter().map(|entry| Watched {
            registry: ADDRESSBOOKS.name,
            entry: entry.name.clone(),
            field: "objects.parent",
            collection: entry.objects.collection.clone(),
            column: entry.objects.parent.clone(),
        });
        let items: Vec<Watched> = files.chain(objects).chain(cards).collect();
        let refused = watch(changes, &items, retention, &mut faults);
        valid.retain(|(entry, _)| !refused.contains(&(FILES.name, entry.name.clone())));
        calendars.retain(|entry| !refused.contains(&(CALENDARS.name, entry.name.clone())));
        books.retain(|entry| !refused.contains(&(ADDRESSBOOKS.name, entry.name.clone())));
    }
    let mut aliases: Vec<String> = valid.iter().flat_map(|(_, aliases)| aliases.iter().cloned()).collect();
    let files: Vec<FileEntry> = valid.into_iter().map(|(entry, _)| entry).collect();
    aliases.extend(calendars.iter().flat_map(|entry| entry.aliases.iter().cloned()));
    aliases.extend(books.iter().flat_map(|entry| entry.aliases.iter().cloned()));
    let mut seen = BTreeSet::new();
    aliases.retain(|alias| seen.insert(alias.clone()));
    (Mapping { files, calendars, books, aliases }, faults)
}

/// True when a cached mapping of the pool `held` at `held_generation` serves a request of `pool` at `generation`: the
/// same pool, at that generation or a newer one. `same` compares two pool keys.
fn serves<K>(held: &K, held_generation: u64, pool: &K, generation: u64, same: impl Fn(&K, &K) -> bool) -> bool {
    same(held, pool) && held_generation >= generation
}

/// True when a mapping built for `pool` at `generation` takes the place of the cached one (`held`): the cache is empty,
/// holds another pool, or holds an older generation of the same pool. An older build never replaces a newer one.
fn replaces<K>(held: Option<(&K, u64)>, pool: &K, generation: u64, same: impl Fn(&K, &K) -> bool) -> bool {
    match held {
        Some((held, held_generation)) if same(held, pool) => generation > held_generation,
        _ => true,
    }
}

/// The cached mapping, with the pool and the generation that it was built for.
type Cached = Mutex<Option<(PoolKey, u64, Arc<Mapping>)>>;

/// The mapping of the current pool generation (ruling 9, amended in Task 6 fix round 1). The key is the pool
/// ([`PoolKey`]) and its generation: a live operation makes a new pool, which counts its generations from 0 again.
#[derive(Default)]
pub struct MappingCache {
    cached: Arc<Cached>,
    /// One build at a time: the second check of the cache, the build, its `watch` and the write of the cache run in one
    /// blocking task that holds the guard ([`gated`]). So the watches of the package are those of the cached mapping, also
    /// when the request that started a build is cancelled.
    gate: Arc<tokio::sync::Mutex<()>>,
}

impl MappingCache {
    /// The mapping of the current generation: parsed, checked and watched at the first request of the generation, which
    /// also logs one `dav_mapping_invalid` line for each entry that it leaves out. The builds run one at a time; a request
    /// that waits for one gets its result.
    ///
    /// # Errors
    /// 503 when no pool runs; 500 when the binary gave no data parts.
    pub async fn current(&self, state: &DavState) -> Result<Arc<Mapping>, DavError> {
        {
            // The pool of the entry is dropped before the wait at the gate: after a swap it must not stay alive.
            let Some(pool) = state.cx.pool() else { return Err(DavError::Busy { retry_after: 1 }) };
            if let Some(mapping) = cached_for(&self.cached, &pool.pool_key(), pool.generation()) {
                return Ok(mapping);
            }
        }
        let (cx, cached, retention) = (state.cx.clone(), self.cached.clone(), state.settings.sync_retention);
        gated(&self.gate, move || build_behind_gate(&cx, &cached, retention)).await.map_err(|_| server_error())?
    }
}

/// The `dav.addressbooks` entries of one pool generation, for the write guard of cards (plan dav-4, Task 3c;
/// [`crate::carddav::guard`]).
type CachedBooks = Option<(PoolKey, u64, Arc<Vec<Arc<BookEntryTyped>>>)>;

/// The checked `dav.addressbooks` entries of the current pool generation for the write guard of cards (plan dav-4, Task
/// 3c). The guard runs inside a write, also on the writer thread, so it cannot wait at the gate of [`MappingCache`]: a
/// build there holds the gate while its `watch` waits for the writer. This cache builds the entries with no watch (a
/// build that reads only the registries and the schema) and logs no fault: the build of [`MappingCache`] logs them. An
/// entry that the watch of that build refuses is still here, so the guard checks more writes, not fewer.
#[derive(Default)]
pub struct GuardBooks {
    cached: Mutex<CachedBooks>,
}

impl GuardBooks {
    /// The entries of the current generation of `cx`; `None` when no pool runs or the context has no data parts. No lock
    /// is held during the build: two builds of one generation give the same entries.
    pub(crate) fn current(&self, cx: &PackageContext) -> Option<Arc<Vec<Arc<BookEntryTyped>>>> {
        let pool = cx.pool()?;
        let (key, generation) = (pool.pool_key(), pool.generation());
        {
            let held = self.cached.lock().unwrap_or_else(PoisonError::into_inner);
            if let Some((held_key, held_generation, books)) = held.as_ref()
                && serves(held_key, *held_generation, &key, generation, PoolKey::same)
            {
                return Some(books.clone());
            }
        }
        let data = cx.system()?;
        let (mapping, _faults) = build(&pool, &data, None, Duration::ZERO);
        let books = Arc::new(mapping.books);
        let mut held = self.cached.lock().unwrap_or_else(PoisonError::into_inner);
        if replaces(held.as_ref().map(|(other, other_generation, _)| (other, *other_generation)), &key, generation, PoolKey::same) {
            *held = Some((key, generation, books.clone()));
        }
        Some(books)
    }

    /// The entries of the current generation, else the entries of the last build (no pool runs: the package stops).
    /// The guard asks it for the collections that it covers, so that a write of a card collection is still covered while
    /// the pool is gone, and its check then fails closed. `None` only before the first build.
    pub(crate) fn current_or_last(&self, cx: &PackageContext) -> Option<Arc<Vec<Arc<BookEntryTyped>>>> {
        self.current(cx).or_else(|| self.cached.lock().unwrap_or_else(PoisonError::into_inner).as_ref().map(|(_, _, books)| books.clone()))
    }
}

/// Runs `work` in `spawn_blocking` behind `gate`. The owned guard moves into the blocking task, so the gate is released
/// only when `work` ends, also when the future of the caller is dropped while `work` runs.
///
/// # Errors
/// The `JoinError` of the blocking task.
async fn gated<T: Send + 'static>(
    gate: &Arc<tokio::sync::Mutex<()>>,
    work: impl FnOnce() -> T + Send + 'static,
) -> Result<T, tokio::task::JoinError> {
    let guard = gate.clone().lock_owned().await;
    ferrobase_spawn::spawn_blocking(move || {
        let _guard = guard;
        work()
    })
    .await
}

/// The mapping in `cached` that serves `pool` at `generation`.
fn cached_for(cached: &Cached, pool: &PoolKey, generation: u64) -> Option<Arc<Mapping>> {
    let cached = cached.lock().unwrap_or_else(PoisonError::into_inner);
    cached
        .as_ref()
        .filter(|(held, held_generation, _)| serves(held, *held_generation, pool, generation, PoolKey::same))
        .map(|(_, _, mapping)| mapping.clone())
}

/// One `dav_mapping_invalid` line for each fault of the generation.
fn log_faults(generation: u64, faults: &[Fault]) {
    for fault in faults {
        tracing::error!(
            event = "dav_mapping_invalid",
            generation,
            registry = fault.registry,
            entry = %fault.entry,
            field = %fault.field,
            reason = %fault.reason,
            "dav_mapping_invalid: the entry {} of {} is left out: {} {}",
            fault.entry,
            fault.registry,
            fault.field,
            fault.reason
        );
    }
}

/// The blocking part of [`MappingCache::current`], behind the gate: the pool of this time, the second check of the
/// cache, the build with its `watch`, the write of the cache and the log.
fn build_behind_gate(cx: &PackageContext, cached: &Cached, retention: Duration) -> Result<Arc<Mapping>, DavError> {
    // The pool of the time of the build: a swap while the request waited at the gate gives the newer pool.
    let Some(pool) = cx.pool() else { return Err(DavError::Busy { retry_after: 1 }) };
    let (key, generation) = (pool.pool_key(), pool.generation());
    if let Some(mapping) = cached_for(cached, &key, generation) {
        return Ok(mapping);
    }
    let Some(data) = cx.system() else {
        tracing::error!(event = "dav_no_data", "the binary gave the package no data parts");
        return Err(server_error());
    };
    let (mapping, faults) = build(&pool, &data, cx.changes().as_ref(), retention);
    let mapping = Arc::new(mapping);
    let mut held = cached.lock().unwrap_or_else(PoisonError::into_inner);
    if !replaces(held.as_ref().map(|(other, other_generation, _)| (other, *other_generation)), &key, generation, PoolKey::same) {
        return Ok(held.as_ref().map_or(mapping, |(_, _, other)| other.clone()));
    }
    *held = Some((key, generation, mapping.clone()));
    drop(held);
    log_faults(generation, &faults);
    Ok(mapping)
}

/// Each condition of the entry check (spec 9.6, ruling 11), each with its twin: the drive entry of the example passes.
#[cfg(test)]
mod tests {
    use super::*;
    use ferrobase_data::{Field, FileOptions, Index, OnDelete, Rules};

    fn field(field_type: FieldType) -> Field {
        Field { field_type, required: false, default: None, read: None, write: None, derived: false, max_bytes: None }
    }

    fn relation(target: &str) -> FieldType {
        FieldType::Relation { target: CollectionName::parse(target).unwrap(), on_delete: OnDelete::Cascade }
    }

    fn file_type() -> FieldType {
        FieldType::File(FileOptions { public: false, max_bytes: Some(10), types: vec![], thumbs: vec![] })
    }

    fn def(fields: &[(&str, FieldType)], indexes: &[&[&str]]) -> Collection {
        Collection {
            fields: fields.iter().map(|(name, field_type)| ((*name).to_string(), field(field_type.clone()))).collect(),
            indexes: indexes
                .iter()
                .map(|fields| Index { fields: fields.iter().map(|f| (*f).to_string()).collect(), unique: false })
                .collect(),
            rules: Rules::default(),
            search: None,
        }
    }

    fn items_fields() -> Vec<(&'static str, FieldType)> {
        vec![
            ("parent", relation("drive/items")),
            ("name", FieldType::Text),
            ("is_folder", FieldType::Bool),
            ("file", file_type()),
            ("owner", relation("users")),
            ("trashed_at", FieldType::Date),
            ("updated", FieldType::Date),
        ]
    }

    fn items_with(change: (&'static str, FieldType)) -> Collection {
        let mut fields = items_fields();
        for item in &mut fields {
            if item.0 == change.0 {
                item.1 = change.1.clone();
            }
        }
        def(&fields, &[&["parent"], &["owner"]])
    }

    fn entry() -> FileEntry {
        let value = RegistryValue {
            package: PackageName::parse("drive").unwrap(),
            value: serde_json::json!({
                "name": "drive",
                "items": {
                    "collection": "drive/items", "parent": "parent", "name": "name", "folder": "is_folder", "file": "file",
                    "owner": "owner", "members": { "collection": "drive/shares", "item": "item", "user": "user" },
                    "deletedAt": "trashed_at", "modified": "updated",
                },
            }),
        };
        parse_file_value(&value).unwrap()
    }

    fn key_of(fault: Option<(&'static str, String)>) -> Option<&'static str> {
        fault.map(|(key, _)| key)
    }

    #[test]
    fn each_column_of_the_items_needs_its_kind() {
        let entry = entry();
        assert_eq!(items_fault(&items_with(("name", FieldType::Text)), &entry), None, "the twin: the drive entry passes");
        let cases = [
            ("parent", FieldType::Text, "parent"),
            ("parent", relation("users"), "parent"),
            ("name", FieldType::Bool, "name"),
            ("is_folder", FieldType::Text, "folder"),
            ("file", FieldType::Text, "file"),
            ("owner", FieldType::Text, "owner"),
            ("owner", relation("drive/items"), "owner"),
            ("trashed_at", FieldType::Text, "deletedAt"),
            ("updated", FieldType::Bool, "modified"),
        ];
        for (column, field_type, key) in cases {
            assert_eq!(key_of(items_fault(&items_with((column, field_type.clone())), &entry)), Some(key), "{column}: {field_type:?}");
        }
    }

    #[test]
    fn a_missing_field_and_a_scope_with_no_index_are_faults() {
        let entry = entry();
        let fields: Vec<_> = items_fields().into_iter().filter(|(name, _)| *name != "is_folder").collect();
        assert_eq!(key_of(items_fault(&def(&fields, &[&["parent"]]), &entry)), Some("folder"));
        assert_eq!(key_of(items_fault(&def(&items_fields(), &[&["owner"], &["owner", "parent"]]), &entry)), Some("parent"));
        assert_eq!(items_fault(&def(&items_fields(), &[&["parent", "name"]]), &entry), None, "an index that parent leads");
        let mut optional = entry.clone();
        (optional.deleted_at, optional.modified) = (None, None);
        let fields: Vec<_> = items_fields().into_iter().filter(|(name, _)| !matches!(*name, "trashed_at" | "updated")).collect();
        assert_eq!(items_fault(&def(&fields, &[&["parent"]]), &optional), None, "deletedAt and modified are optional");
    }

    #[test]
    fn the_shares_need_a_user_and_an_item() {
        let members = entry().members.unwrap();
        let shares = |item: FieldType, user: FieldType, indexes: &[&[&str]]| def(&[("item", item), ("user", user)], indexes);
        let good = shares(relation("drive/items"), relation("users"), &[&["item", "user"], &["user"]]);
        assert_eq!(members_fault(&good, "drive/items", &members), None, "the twin: the shares of drive pass");
        let cases = [
            (shares(relation("drive/items"), FieldType::Text, &[&["user"]]), "members.user"),
            (shares(relation("drive/items"), relation("drive/items"), &[&["user"]]), "members.user"),
            (shares(FieldType::Text, relation("users"), &[&["user"]]), "members.item"),
            (shares(relation("users"), relation("users"), &[&["user"]]), "members.item"),
            (shares(relation("drive/items"), relation("users"), &[&["item", "user"]]), "members.user"),
        ];
        for (index, (def, key)) in cases.iter().enumerate() {
            assert_eq!(key_of(members_fault(def, "drive/items", &members)), Some(*key), "case {index}");
        }
    }

    #[test]
    fn a_collection_of_another_package_is_a_fault() {
        let drive = PackageName::parse("drive").unwrap();
        let stray = PackageName::parse("stray").unwrap();
        let access = PackageAccess::new(BTreeMap::from([(drive.clone(), Default::default()), (stray.clone(), Default::default())]));
        assert_eq!(owner_fault(&access, "drive/items", &drive), None, "the twin: drive owns drive/items");
        assert!(owner_fault(&access, "drive/items", &stray).is_some_and(|reason| reason.contains("owned by the package drive")));
        assert!(owner_fault(&access, "users", &drive).is_some(), "a core collection belongs to no entry");
    }

    #[test]
    fn two_entries_of_one_name_are_both_left_out() {
        let value = |name: &str, package: &str| RegistryValue {
            package: PackageName::parse(package).unwrap(),
            value: serde_json::json!({ "name": name }),
        };
        let mut faults = Vec::new();
        let kept = without_twins("dav.files", vec![value("a", "one"), value("b", "one"), value("a", "two")], &mut faults);
        assert_eq!(kept.iter().map(|(name, _)| name.as_str()).collect::<Vec<_>>(), ["b"]);
        assert_eq!(faults.len(), 2, "{faults:?}");
        assert!(faults.iter().all(|fault| fault.entry == "a" && fault.field == "name"), "{faults:?}");
    }

    /// Fix round 2 (N1): a request that is cancelled while its build runs does not free the gate; a second build waits
    /// until the first one ends, and no two builds run at one time. The build is a seam that waits on a channel of the
    /// test: no sleep.
    #[tokio::test]
    async fn a_cancelled_build_keeps_the_gate_until_it_ends() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let gate = Arc::new(tokio::sync::Mutex::new(()));
        let log = Arc::new(Mutex::new(Vec::<&'static str>::new()));
        let (running, most) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
        let work = |name: &'static str, wait: Option<std::sync::mpsc::Receiver<()>>| {
            let (log, running, most) = (log.clone(), running.clone(), most.clone());
            move || {
                let now = running.fetch_add(1, Ordering::SeqCst) + 1;
                most.fetch_max(now, Ordering::SeqCst);
                if let Some(wait) = wait {
                    wait.recv().unwrap();
                }
                log.lock().unwrap().push(name);
                running.fetch_sub(1, Ordering::SeqCst);
            }
        };
        let (started, on_start) = std::sync::mpsc::channel::<()>();
        let (release, on_release) = std::sync::mpsc::channel::<()>();
        let first_work = work("first ends", Some(on_release));
        let first = ferrobase_spawn::spawn({
            let gate = gate.clone();
            async move {
                gated(&gate, move || {
                    started.send(()).unwrap();
                    first_work();
                })
                .await
            }
        });
        ferrobase_spawn::spawn_blocking(move || on_start.recv()).await.unwrap().unwrap();
        first.abort();
        assert!(first.await.unwrap_err().is_cancelled(), "the request of the first build is cancelled");
        assert!(gate.try_lock().is_err(), "the build of the cancelled request still holds the gate");
        let second = ferrobase_spawn::spawn({
            let (gate, second_work) = (gate.clone(), work("second runs", None));
            async move { gated(&gate, second_work).await }
        });
        release.send(()).unwrap();
        second.await.unwrap().unwrap();
        assert_eq!(*log.lock().unwrap(), ["first ends", "second runs"]);
        assert_eq!(most.load(Ordering::SeqCst), 1, "one build at a time");
        assert!(gate.try_lock().is_ok(), "the gate is free after both builds");
    }

    /// The key rule of the cache (fix round 1): the same pool at the same or a newer generation serves; another pool never
    /// serves, also at the same number; a newer generation of the same pool replaces, an older one never does; a build of
    /// another pool replaces.
    #[test]
    fn the_cache_keys_on_the_pool_and_its_generation() {
        let same = |a: &u8, b: &u8| a == b;
        assert!(serves(&1, 3, &1, 3, same), "the same pool and generation");
        assert!(serves(&1, 4, &1, 3, same), "a newer generation of the same pool");
        assert!(!serves(&1, 3, &1, 4, same), "an older cache");
        assert!(!serves(&1, 0, &2, 0, same), "another pool at the same number");
        assert!(replaces(None, &1, 0, same), "an empty cache");
        assert!(replaces(Some((&1, 3)), &1, 4, same), "a newer generation of the same pool");
        assert!(!replaces(Some((&1, 4)), &1, 3, same), "an older build never replaces");
        assert!(!replaces(Some((&1, 4)), &1, 4, same), "the same generation stays");
        assert!(replaces(Some((&1, 4)), &2, 0, same), "another pool replaces");
    }

    #[test]
    fn check_fields_names_the_key_at_fault() {
        let want = [(FOLDER, Some("name"))];
        assert_eq!(check_fields(&items_with(("name", FieldType::Text)), &[(PARENT, Some("parent"))]), Ok(()));
        let fault = check_fields(&items_with(("name", FieldType::Text)), &want).unwrap_err();
        assert!(fault.starts_with("folder: "), "{fault}");
        assert_eq!(
            check_fields(&items_with(("name", FieldType::Text)), &[(FieldWant { required: true, ..MODIFIED }, None)]).unwrap_err(),
            "modified: is missing"
        );
    }

    #[test]
    fn a_derived_text_field_cannot_be_the_name() {
        let want = [(PARENT, Some("parent")), (NAME, Some("name"))];
        let mut items = items_with(("name", FieldType::Text));
        assert_eq!(check_fields(&items, &want), Ok(()), "the twin: a plain text field");
        if let Some(name) = items.fields.get_mut("name") {
            name.derived = true;
        }
        assert_eq!(check_fields(&items, &want).unwrap_err(), "name: names the field name, which is derived: no user reads or writes it");
    }
}
