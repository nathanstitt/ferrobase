CREATE TABLE notes_notes (
    id TEXT PRIMARY KEY,
    title TEXT NOT NULL,
    private INTEGER NOT NULL,
    owner TEXT NOT NULL,
    _version INTEGER NOT NULL DEFAULT 1
);
