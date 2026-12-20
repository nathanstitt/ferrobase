-- ferrobase migration, format 1
-- up
CREATE TABLE _dav_walks (id TEXT PRIMARY KEY, user TEXT NOT NULL, entry TEXT NOT NULL, root TEXT NOT NULL, mark INTEGER, created_at INTEGER NOT NULL) STRICT;
CREATE TABLE _dav_walk_folders (walk TEXT NOT NULL, folder TEXT NOT NULL, depth INTEGER NOT NULL, after TEXT, PRIMARY KEY (walk, folder)) STRICT, WITHOUT ROWID;
CREATE INDEX "ix__dav_walk_folders:walk,depth" ON _dav_walk_folders (walk, depth);
-- down
-- This step loses the data of: _dav_walk_folders, _dav_walks
DROP TABLE _dav_walk_folders;
DROP TABLE _dav_walks;
