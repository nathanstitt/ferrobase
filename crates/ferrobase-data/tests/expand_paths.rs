//! Expand paths and the expand plan (spec sections 6.2 and 12): the nodes in breadth-first order, the
//! refusals with their reasons, the split of a back-relation segment at the last `_via_`, the package scope.
use ferrobase_data::{
    CollectionName, ExpandError, ExpandPlan, Link, MAX_EXPAND_DEPTH, MAX_EXPAND_PATH_BYTES, MAX_EXPAND_PATHS, PackageName, QueryError,
    Schema,
};
use serde_json::{Value, json};

/// A relation field to `target`.
fn rel(target: &str) -> Value {
    json!({ "type": "relation", "target": target, "onDelete": "cascade", "required": false })
}

/// A relation field whose value only its row's owner reads.
fn hidden_rel(target: &str) -> Value {
    json!({ "type": "relation", "target": target, "onDelete": "cascade", "required": false,
            "read": { "eq": [{ "field": "owner" }, { "user": "id" }] } })
}

fn text() -> Value {
    json!({ "type": "text", "required": false })
}

fn collection(fields: Value, indexes: &[&[&str]]) -> Value {
    let indexes: Vec<Value> = indexes.iter().map(|fields| json!({ "fields": fields, "unique": false })).collect();
    json!({
        "fields": fields,
        "indexes": indexes,
        "rules": { "read": { "and": [] }, "create": { "and": [] }, "update": { "and": [] }, "delete": { "and": [] } }
    })
}

/// Package `notes`. `authors` and `teams` point at each other; `comments` has a back field with a plain
/// index (`note`), with a multi-column index where it is the first column (`author`) and where it is the
/// second column (`second`), and with no index (`unindexed`); `uniques` has a unique index; `nodes` is a
/// tree, with a self relation `sibling` that has no index; `things`, `a`, `a_via_b` and `p` have names with `_via_`.
fn notes_package() -> Value {
    let mut uniques = collection(json!({ "unique_note": rel("notes"), "owner": text() }), &[]);
    uniques["indexes"] = json!([{ "fields": ["unique_note", "owner"], "unique": true }]);
    json!({
        "formatVersion": 2,
        "collections": {
            "authors": collection(json!({
                "name": text(), "owner": text(), "team": rel("teams"), "last_note": rel("notes"),
                "secret_ref": hidden_rel("teams"),
            }), &[&["team"], &["last_note"], &["secret_ref"]]),
            "teams": collection(json!({ "name": text(), "lead": rel("authors") }), &[&["lead"]]),
            "notes": collection(json!({
                "title": text(), "owner": rel("users"), "author": rel("authors"), "tags": { "type": "json", "required": false },
                "secret_author": hidden_rel("authors"),
            }), &[&["owner"]]),
            "comments": collection(json!({
                "note": rel("notes"), "author": rel("authors"), "second": rel("notes"), "unindexed": rel("notes"),
                "reply_to": rel("comments"), "owner": text(), "hidden_note": hidden_rel("notes"),
            }), &[&["note"], &["author", "note"], &["note", "second"], &["reply_to"], &["hidden_note"]]),
            "uniques": uniques,
            "nodes": collection(json!({ "parent": rel("nodes"), "sibling": rel("nodes"), "label": text() }), &[&["parent"]]),
            "things": collection(json!({ "a_via_b": rel("authors"), "owner": text() }), &[]),
            "a": collection(json!({ "b": rel("things"), "b_via_c": rel("things") }), &[&["b"], &["b_via_c"]]),
            "a_via_b": collection(json!({ "c": rel("things") }), &[&["c"]]),
            "p": collection(json!({ "q_via_r": rel("things") }), &[&["q_via_r"]]),
        }
    })
}

/// Package `blog`, which has a `reviews` collection that no collection of `notes` may reach.
fn blog_package() -> Value {
    json!({
        "formatVersion": 2,
        "collections": { "reviews": collection(json!({ "note": text(), "who": rel("users") }), &[&["who"]]) }
    })
}

fn core_package() -> Value {
    json!({ "formatVersion": 2, "collections": { "users": collection(json!({ "name": text() }), &[]) } })
}

fn schema_of(notes: &Value) -> Schema {
    let compile = |package: PackageName, document: &Value| Schema::from_compiled(&package, &document.to_string()).unwrap();
    let mut schema = compile(PackageName::core(), &core_package());
    schema.merge(compile(PackageName::parse("notes").unwrap(), notes)).unwrap();
    schema.merge(compile(PackageName::parse("blog").unwrap(), &blog_package())).unwrap();
    schema.validate().unwrap();
    schema
}

fn name(address: &str) -> CollectionName {
    CollectionName::parse(address).unwrap()
}

fn plan_in(schema: &Schema, root: &str, list: &[&str]) -> Result<ExpandPlan, ExpandError> {
    let paths: Vec<String> = list.iter().map(|path| (*path).to_string()).collect();
    schema.expand_plan(&name(root), &paths)
}

fn expand(root: &str, list: &[&str]) -> Result<ExpandPlan, ExpandError> {
    plan_in(&schema_of(&notes_package()), root, list)
}

type Shape = (String, Option<usize>, String, String);

/// A node as a short tuple: path, parent index, collection, and the link.
fn shape(plan: &ExpandPlan) -> Vec<Shape> {
    plan.nodes()
        .iter()
        .map(|node| {
            let link = match &node.link {
                Link::Forward { field } => format!("forward {field}"),
                Link::Back { field } => format!("back {field}"),
            };
            (node.path.clone(), node.parent, node.collection.to_string(), link)
        })
        .collect()
}

fn row(path: &str, parent: Option<usize>, collection: &str, link: &str) -> Shape {
    (path.into(), parent, collection.into(), link.into())
}

#[test]
fn a_forward_and_a_back_segment_make_nodes_with_their_links() {
    let plan = expand("notes/notes", &["author", "comments_via_note"]).unwrap();
    assert_eq!(
        shape(&plan),
        vec![row("author", None, "notes/authors", "forward author"), row("comments_via_note", None, "notes/comments", "back note"),]
    );
}

#[test]
fn nodes_are_breadth_first_with_prefixes_added_and_repeats_merged() {
    let plan = expand("notes/notes", &["comments_via_note.author", "author", "author.team", "comments_via_note", "author"]).unwrap();
    assert_eq!(
        shape(&plan),
        vec![
            row("comments_via_note", None, "notes/comments", "back note"),
            row("author", None, "notes/authors", "forward author"),
            row("comments_via_note.author", Some(0), "notes/authors", "forward author"),
            row("author.team", Some(1), "notes/teams", "forward team"),
        ]
    );
}

#[test]
fn a_prefix_and_a_repeat_are_not_errors() {
    let once = expand("notes/notes", &["author.team"]).unwrap();
    let with_prefix_and_repeat = expand("notes/notes", &["author", "author.team", "author.team", "author"]).unwrap();
    assert_eq!(once, with_prefix_and_repeat);
    assert_eq!(once.nodes().len(), 2);
}

#[test]
fn the_plan_is_the_same_each_time_it_is_made() {
    let list = ["comments_via_note.author.team", "author.team.lead", "author"];
    assert_eq!(expand("notes/notes", &list).unwrap(), expand("notes/notes", &list).unwrap());
}

#[test]
fn every_parent_is_before_its_children() {
    let plan =
        expand("notes/notes", &["comments_via_note.author.team", "author.team.lead", "author", "comments_via_note.reply_to"]).unwrap();
    for (index, node) in plan.nodes().iter().enumerate() {
        assert!(node.parent.is_none_or(|parent| parent < index), "{} has a later parent", node.path);
    }
    let depths: Vec<usize> = plan.nodes().iter().map(|node| node.path.split('.').count()).collect();
    assert!(depths.is_sorted(), "{depths:?}");
}

#[test]
fn children_and_link_fields_of_the_root_and_of_a_node() {
    let plan =
        expand("notes/notes", &["author", "comments_via_note", "comments_via_note.author", "author.team", "comments_via_note.reply_to"])
            .unwrap();
    let root: Vec<&str> = plan.children(None).map(|(_, node)| node.path.as_str()).collect();
    assert_eq!(root, ["author", "comments_via_note"]);
    assert_eq!(plan.link_fields(None), ["author"]);
    let comments = plan.children(None).find(|(_, node)| node.path == "comments_via_note").unwrap().0;
    let under: Vec<&str> = plan.children(Some(comments)).map(|(_, node)| node.path.as_str()).collect();
    assert_eq!(under, ["comments_via_note.author", "comments_via_note.reply_to"]);
    assert_eq!(plan.link_fields(Some(comments)), ["author", "reply_to"]);
    let author = plan.children(None).find(|(_, node)| node.path == "author").unwrap().0;
    assert_eq!(plan.link_fields(Some(author)), ["team"]);
    let leaf = plan.children(Some(author)).next().unwrap().0;
    assert!(plan.link_fields(Some(leaf)).is_empty());
}

#[test]
fn link_fields_leaves_out_back_links_and_deeper_nodes() {
    let plan = expand("notes/notes", &["author", "author.team", "comments_via_note", "authors_via_last_note"]).unwrap();
    assert_eq!(plan.link_fields(None), ["author"]);
}

#[test]
fn a_back_relation_and_a_forward_segment_with_one_target_are_two_nodes() {
    let plan = expand("notes/notes", &["author", "authors_via_last_note"]).unwrap();
    assert_eq!(
        shape(&plan),
        vec![row("author", None, "notes/authors", "forward author"), row("authors_via_last_note", None, "notes/authors", "back last_note"),]
    );
}

#[test]
fn a_package_collection_expands_to_a_core_collection() {
    let plan = expand("notes/notes", &["owner"]).unwrap();
    assert_eq!(shape(&plan), vec![row("owner", None, "users", "forward owner")]);
}

#[test]
fn a_self_relation_goes_to_depth_three_in_both_directions() {
    let forward = expand("notes/nodes", &["parent.parent.parent"]).unwrap();
    assert_eq!(
        shape(&forward),
        vec![
            row("parent", None, "notes/nodes", "forward parent"),
            row("parent.parent", Some(0), "notes/nodes", "forward parent"),
            row("parent.parent.parent", Some(1), "notes/nodes", "forward parent"),
        ]
    );
    let back = expand("notes/nodes", &["nodes_via_parent.nodes_via_parent.nodes_via_parent"]).unwrap();
    assert_eq!(back.nodes().len(), 3);
    assert!(back.nodes().iter().all(|node| node.link == Link::Back { field: "parent".into() }));
    let mixed = expand("notes/nodes", &["nodes_via_parent.parent.nodes_via_parent"]).unwrap();
    assert_eq!(mixed.nodes()[2].parent, Some(1));
    assert!(matches!(expand("notes/nodes", &["parent.parent.parent.parent"]), Err(ExpandError::TooDeep { .. })));
}

#[test]
fn a_cycle_through_two_collections_goes_to_depth_three() {
    let plan = expand("notes/authors", &["team.lead.team"]).unwrap();
    let collections: Vec<String> = plan.nodes().iter().map(|node| node.collection.to_string()).collect();
    assert_eq!(collections, ["notes/teams", "notes/authors", "notes/teams"]);
}

#[test]
fn a_back_field_may_be_the_first_column_of_a_plain_a_multi_column_or_a_unique_index() {
    assert!(expand("notes/notes", &["comments_via_note"]).is_ok(), "a plain index");
    assert!(expand("notes/authors", &["comments_via_author"]).is_ok(), "the first column of a multi-column index");
    assert!(expand("notes/notes", &["uniques_via_unique_note"]).is_ok(), "the first column of a unique index");
}

#[test]
fn the_split_is_at_the_last_via_when_it_is_the_only_reading() {
    // The collection `a_via_b` has the field `c` that targets `things`. Drop `a.b_via_c`, so that the
    // other split (collection `a`, field `b_via_c`) does not name a relation.
    let mut document = notes_package();
    document["collections"]["a"]["fields"].as_object_mut().unwrap().remove("b_via_c");
    document["collections"]["a"]["indexes"] = json!([{ "fields": ["b"], "unique": false }]);
    document["collections"]["things"]["fields"].as_object_mut().unwrap().remove("a_via_b");
    let plan = plan_in(&schema_of(&document), "notes/things", &["a_via_b_via_c"]).unwrap();
    assert_eq!(plan.nodes()[0].collection, name("notes/a_via_b"));
    assert_eq!(plan.nodes()[0].link, Link::Back { field: "c".into() });
}

#[test]
fn a_split_that_is_not_the_last_does_not_name_a_relation() {
    // `p` has the field `q_via_r` that targets `things`: the reading "collection `p`, field `q_via_r`"
    // is valid but not at the last `_via_`, and nothing else reads `p_via_q_via_r`.
    let result = expand("notes/things", &["p_via_q_via_r"]);
    assert!(matches!(result, Err(ExpandError::UnknownSegment { ref segment, .. }) if segment == "p_via_q_via_r"), "{result:?}");
}

#[test]
fn two_splits_that_both_name_a_relation_are_ambiguous() {
    // Collection `a`, field `b_via_c`; and collection `a_via_b`, field `c`: both target `things`.
    let result = expand("notes/things", &["a_via_b_via_c"]);
    assert!(matches!(result, Err(ExpandError::AmbiguousSegment { ref segment, .. }) if segment == "a_via_b_via_c"), "{result:?}");
}

#[test]
fn a_forward_field_and_a_back_split_with_one_name_are_ambiguous() {
    // `things.a_via_b` is a forward field, and the back-relation of collection `a` over its field `b`.
    let result = expand("notes/things", &["a_via_b"]);
    assert!(matches!(result, Err(ExpandError::AmbiguousSegment { ref segment, .. }) if segment == "a_via_b"), "{result:?}");
}

#[test]
fn edge_cases_of_the_via_marker_are_unknown_segments() {
    for segment in ["_via_note", "comments_via_", "_via_", "via", "comments_via_via_note", "comments__via_note"] {
        let result = expand("notes/notes", &[segment]);
        assert!(matches!(result, Err(ExpandError::UnknownSegment { .. })), "{segment}: {result:?}");
    }
}

#[test]
fn a_back_relation_from_core_into_a_package_is_refused() {
    let result = expand("users", &["notes_via_owner"]);
    assert!(matches!(result, Err(ExpandError::OtherPackage { ref segment, .. }) if segment == "notes_via_owner"), "{result:?}");
}

#[test]
fn a_back_segment_names_a_collection_of_the_same_package_only() {
    // `blog/reviews` exists but is not a collection of package `notes`.
    let result = expand("notes/notes", &["reviews_via_note"]);
    assert!(matches!(result, Err(ExpandError::OtherPackage { .. })), "{result:?}");
}

fn unknown(segment: &str, path: &str) -> String {
    format!(
        "the segment \"{segment}\" of the path \"{path}\" names no relation (a back-relation is \"<collection>_via_<field>\", split at the last \"_via_\")"
    )
}

fn refusals() -> Vec<(&'static str, Vec<&'static str>, &'static str, String)> {
    vec![
        ("no path", vec![], "notes/notes", "expand needs at least one path".into()),
        ("an empty path", vec![""], "notes/notes", "the path \"\" has an empty segment".into()),
        ("an empty first segment", vec![".author"], "notes/notes", "the path \".author\" has an empty segment".into()),
        ("an empty middle segment", vec!["author..team"], "notes/notes", "the path \"author..team\" has an empty segment".into()),
        ("an empty last segment", vec!["author."], "notes/notes", "the path \"author.\" has an empty segment".into()),
        (
            "a path over the depth",
            vec!["author.team.lead.team"],
            "notes/notes",
            "the path \"author.team.lead.team\" has more than 3 segments".into(),
        ),
        ("an unknown root", vec!["author"], "notes/missing", "unknown collection \"notes/missing\"".into()),
        ("an unknown field", vec!["nope"], "notes/notes", unknown("nope", "nope")),
        ("an unknown segment after a valid one", vec!["author.nope"], "notes/notes", unknown("nope", "author.nope")),
        ("an unknown child", vec!["ghosts_via_note"], "notes/notes", unknown("ghosts_via_note", "ghosts_via_note")),
        ("an unknown child field", vec!["comments_via_ghost"], "notes/notes", unknown("comments_via_ghost", "comments_via_ghost")),
        ("a text field", vec!["title"], "notes/notes", "the segment \"title\" of the path \"title\" is not a relation field".into()),
        ("a json field", vec!["tags"], "notes/notes", "the segment \"tags\" of the path \"tags\" is not a relation field".into()),
        ("the id field", vec!["id"], "notes/notes", "the segment \"id\" of the path \"id\" is not a relation field".into()),
        (
            "a back child field that is not a relation",
            vec!["comments_via_owner"],
            "notes/notes",
            "the segment \"comments_via_owner\" of the path \"comments_via_owner\" is not a relation field".into(),
        ),
        (
            "a back child field that points elsewhere",
            vec!["comments_via_author"],
            "notes/notes",
            "the segment \"comments_via_author\" of the path \"comments_via_author\" names a relation field that does not point to the collection before it".into(),
        ),
        (
            "a core root with a package child",
            vec!["notes_via_owner"],
            "users",
            "the segment \"notes_via_owner\" of the path \"notes_via_owner\" names a collection of another package".into(),
        ),
        (
            "a collection of another package",
            vec!["reviews_via_note"],
            "notes/notes",
            "the segment \"reviews_via_note\" of the path \"reviews_via_note\" names a collection of another package".into(),
        ),
        (
            "an ambiguous segment",
            vec!["a_via_b_via_c"],
            "notes/things",
            "the segment \"a_via_b_via_c\" of the path \"a_via_b_via_c\" names more than one relation".into(),
        ),
        (
            "a forward link with a field read rule",
            vec!["secret_author"],
            "notes/notes",
            "the path \"secret_author\" goes through the field \"secret_author\", which has a read rule".into(),
        ),
        (
            "a forward link with a field read rule below another segment",
            vec!["author.secret_ref"],
            "notes/notes",
            "the path \"author.secret_ref\" goes through the field \"secret_ref\", which has a read rule".into(),
        ),
        (
            "a back link with a field read rule",
            vec!["comments_via_hidden_note"],
            "notes/notes",
            "the path \"comments_via_hidden_note\" goes through the field \"hidden_note\", which has a read rule".into(),
        ),
        (
            "a back field with no index",
            vec!["comments_via_unindexed"],
            "notes/notes",
            "the path \"comments_via_unindexed\" reads \"notes/comments\" by the field \"unindexed\", which has no index: declare an index on the field".into(),
        ),
        ("two underscores around via", vec!["a__via__b"], "notes/notes", unknown("a__via__b", "a__via__b")),
        ("a segment with a space", vec!["author "], "notes/notes", unknown("author ", "author ")),
        ("a segment with an upper-case letter", vec!["Author"], "notes/notes", unknown("Author", "Author")),
        (
            "a self back link over a field with no index",
            vec!["nodes_via_sibling"],
            "notes/nodes",
            "the path \"nodes_via_sibling\" reads \"notes/nodes\" by the field \"sibling\", which has no index: declare an index on the field".into(),
        ),
        (
            "a back field that is the second column of an index",
            vec!["comments_via_second"],
            "notes/notes",
            "the path \"comments_via_second\" reads \"notes/comments\" by the field \"second\", which has no index: declare an index on the field".into(),
        ),
    ]
}

#[test]
fn every_refusal_gives_its_reason() {
    for (case, list, root, message) in refusals() {
        let error = expand(root, &list).expect_err(case);
        assert_eq!(error.to_string(), message, "{case}");
    }
}

#[test]
fn every_refusal_is_its_own_kind() {
    let kind = |root: &str, list: &[&str]| expand(root, list).unwrap_err();
    assert!(matches!(kind("notes/notes", &[]), ExpandError::NoPaths));
    assert!(matches!(kind("notes/notes", &["a."]), ExpandError::EmptySegment { .. }));
    assert!(matches!(kind("notes/notes", &["a.b.c.d"]), ExpandError::TooDeep { limit: MAX_EXPAND_DEPTH, .. }));
    assert!(matches!(kind("notes/missing", &["a"]), ExpandError::UnknownRoot { .. }));
    assert!(matches!(kind("notes/notes", &["nope"]), ExpandError::UnknownSegment { .. }));
    assert!(matches!(kind("notes/notes", &["title"]), ExpandError::NotARelation { .. }));
    assert!(matches!(kind("notes/notes", &["comments_via_author"]), ExpandError::WrongTarget { .. }));
    assert!(matches!(kind("users", &["notes_via_owner"]), ExpandError::OtherPackage { .. }));
    assert!(matches!(kind("notes/things", &["a_via_b"]), ExpandError::AmbiguousSegment { .. }));
    assert!(matches!(kind("notes/notes", &["secret_author"]), ExpandError::HiddenLink { .. }));
    assert!(matches!(kind("notes/notes", &["comments_via_unindexed"]), ExpandError::UnindexedLink { .. }));
    assert!(matches!(kind("notes/notes", &[&"a".repeat(MAX_EXPAND_PATH_BYTES + 1)]), ExpandError::PathTooLong { .. }));
}

/// A path of more than 256 bytes is refused before it is parsed, with a message that does not hold the
/// path: an error text never echoes a large input. A path of 256 bytes is parsed (and refused here for
/// what it names, with the path in the message).
#[test]
fn a_path_over_256_bytes_is_refused_before_it_is_parsed_and_its_text_is_not_echoed() {
    assert_eq!(MAX_EXPAND_PATH_BYTES, 256);
    let long = "x".repeat(MAX_EXPAND_PATH_BYTES + 1);
    // Also a path that the parse would refuse for its segments: the length decides first.
    let deep = "a.".repeat(129);
    for (path, root) in [(long.as_str(), "notes/notes"), (deep.as_str(), "notes/notes"), (long.as_str(), "notes/missing")] {
        let error = expand(root, &["author", path]).unwrap_err();
        assert_eq!(error, ExpandError::PathTooLong { limit: MAX_EXPAND_PATH_BYTES }, "{root}");
        assert_eq!(error.to_string(), "a path of expand has more than 256 bytes");
        assert!(!error.to_string().contains("xxx") && !error.to_string().contains("a.a."), "{error}");
    }
    let most = "x".repeat(MAX_EXPAND_PATH_BYTES);
    let error = expand("notes/notes", &[most.as_str()]).unwrap_err();
    assert_eq!(error.to_string(), unknown(&most, &most));
}

#[test]
fn more_than_the_most_paths_is_refused_also_when_they_repeat() {
    let many: Vec<&str> = std::iter::repeat_n("author", MAX_EXPAND_PATHS + 1).collect();
    let error = expand("notes/notes", &many).unwrap_err();
    assert_eq!(error, ExpandError::TooManyPaths { limit: MAX_EXPAND_PATHS });
    assert_eq!(error.to_string(), "expand has more than 16 paths");
    let allowed: Vec<&str> = std::iter::repeat_n("author", MAX_EXPAND_PATHS).collect();
    assert!(expand("notes/notes", &allowed).is_ok());
}

#[test]
fn a_hidden_link_is_refused_by_the_plan_alone_whatever_the_user() {
    // The plan has no user: the refusal cannot depend on who reads, so it tells nothing about a row.
    let first = expand("notes/notes", &["secret_author"]).unwrap_err();
    let second = expand("notes/notes", &["secret_author"]).unwrap_err();
    assert_eq!(first, second);
    assert!(matches!(first, ExpandError::HiddenLink { ref field, .. } if field == "secret_author"));
}

#[test]
fn the_error_of_a_query_has_the_code_invalid_expand() {
    let error = QueryError::InvalidExpand(ExpandError::NoPaths);
    assert_eq!(error.code(), "invalid_expand");
    assert_eq!(error.to_string(), "invalid expand: expand needs at least one path");
}
