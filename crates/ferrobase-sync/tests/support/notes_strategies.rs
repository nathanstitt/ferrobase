//! The generators of the shared harness `ferrobase_sync::test_support::notes_harness`, for the property tests
//! of expand (`expand_property.rs`) and of key subscriptions (`keys_property.rs`).
use ferrobase_sync::test_support::notes_harness::{
    AUTHOR_IDS, AuthorSet, COMMENT_IDS, CommentSet, FIXED_PATHS, LABEL_IDS, NAMES, NOTE_IDS, NoteSet, Op, PROJECTS, PathKind, SECRETS,
    TASK_IDS, TITLES, USERS,
};
use proptest::prelude::*;

fn rank() -> impl Strategy<Value = Option<i64>> {
    prop::option::weighted(0.8, -2i64..=2)
}

/// One write of any kind.
pub fn op() -> impl Strategy<Value = Op> {
    let user = 0..USERS.len();
    let note = 0..NOTE_IDS;
    let note_set = prop_oneof![
        2 => (0..TITLES.len()).prop_map(NoteSet::Title),
        2 => rank().prop_map(NoteSet::Rank),
        1 => user.clone().prop_map(NoteSet::Owner),
        2 => any::<bool>().prop_map(NoteSet::Private),
        2 => (0..AUTHOR_IDS).prop_map(NoteSet::Author),
        2 => prop::option::of(note.clone()).prop_map(NoteSet::Parent),
        2 => prop::option::of(0..LABEL_IDS).prop_map(NoteSet::Label),
    ];
    let author_set = prop_oneof![
        2 => (0..NAMES.len()).prop_map(AuthorSet::Name),
        2 => any::<bool>().prop_map(AuthorSet::Private),
        2 => prop::option::of(0..SECRETS.len()).prop_map(AuthorSet::Secret),
        1 => user.clone().prop_map(AuthorSet::User),
    ];
    let comment_set = prop_oneof![
        3 => prop::option::weighted(0.9, 0..3usize).prop_map(CommentSet::Note),
        2 => prop::option::of(0..AUTHOR_IDS).prop_map(CommentSet::Author),
        2 => any::<bool>().prop_map(CommentSet::Private),
        1 => user.clone().prop_map(CommentSet::Owner),
    ];
    prop_oneof![
        3 => (note.clone(), 0..TITLES.len(), rank(), user.clone(), prop::bool::weighted(0.3), 0..AUTHOR_IDS,
              prop::option::weighted(0.3, note.clone()), prop::option::weighted(0.4, 0..LABEL_IDS))
            .prop_map(|(note, title, rank, owner, private, author, parent, label)| Op::NoteInsert { note, title, rank, owner, private, author, parent, label }),
        6 => (note.clone(), note_set).prop_map(|(note, set)| Op::NoteSet { note, set }),
        1 => note.clone().prop_map(|note| Op::NoteDelete { note }),
        1 => (0..AUTHOR_IDS, user.clone(), prop::bool::weighted(0.3), prop::option::of(0..SECRETS.len()))
            .prop_map(|(author, user, private, secret)| Op::AuthorInsert { author, user, private, secret }),
        3 => (0..AUTHOR_IDS, author_set).prop_map(|(author, set)| Op::AuthorSet { author, set }),
        1 => (0..AUTHOR_IDS).prop_map(|author| Op::AuthorDelete { author }),
        // The note of a new comment is one of the first notes more often, so that parents get several children.
        4 => (0..COMMENT_IDS, prop::option::weighted(0.9, 0..3usize), prop::option::of(0..AUTHOR_IDS), user.clone(), prop::bool::weighted(0.3))
            .prop_map(|(comment, note, author, owner, private)| Op::CommentInsert { comment, note, author, owner, private }),
        4 => (0..COMMENT_IDS, comment_set).prop_map(|(comment, set)| Op::CommentSet { comment, set }),
        2 => (0..COMMENT_IDS).prop_map(|comment| Op::CommentDelete { comment }),
        2 => (0..TASK_IDS, note.clone(), 0..PROJECTS.len()).prop_map(|(task, note, project)| Op::TaskInsert { task, note, project }),
        1 => (0..TASK_IDS, note).prop_map(|(task, note)| Op::TaskMove { task, note }),
        1 => (0..TASK_IDS, 0..PROJECTS.len()).prop_map(|(task, project)| Op::TaskProject { task, project }),
        1 => (0..TASK_IDS).prop_map(|task| Op::TaskDelete { task }),
        1 => (0..LABEL_IDS, 0..PROJECTS.len()).prop_map(|(label, project)| Op::LabelInsert { label, project }),
        1 => (0..LABEL_IDS, 0..PROJECTS.len()).prop_map(|(label, project)| Op::LabelProject { label, project }),
        1 => (0..LABEL_IDS).prop_map(|label| Op::LabelDelete { label }),
        2 => (0..PROJECTS.len(), user.clone()).prop_map(|(project, user)| Op::MemberInsert { project, user }),
        2 => (0..PROJECTS.len(), user).prop_map(|(project, user)| Op::MemberDelete { project, user }),
    ]
}

/// One write or a batch of 2 to 4 writes (several levels in one commit).
pub fn ops() -> impl Strategy<Value = Vec<Op>> {
    prop_oneof![3 => prop::collection::vec(op(), 1..=1), 2 => prop::collection::vec(op(), 2..=4)]
}

/// One path of a subscription of `notes`: a random walk of depth 1 to 3, or one of the fixed paths.
pub fn path_kind() -> impl Strategy<Value = PathKind> {
    prop_oneof![
        3 => (0..3usize, any::<[usize; 3]>()).prop_map(|(depth, seeds)| PathKind::Walk(depth, seeds)),
        2 => (0..FIXED_PATHS.len()).prop_map(PathKind::Fixed),
    ]
}
