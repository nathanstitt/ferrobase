-- ferrobase migration, format 1
-- up
CREATE TABLE _dav_props (user TEXT NOT NULL, resource TEXT NOT NULL, name TEXT NOT NULL, value TEXT NOT NULL, updated_at INTEGER NOT NULL, PRIMARY KEY (user, resource, name)) STRICT, WITHOUT ROWID;
CREATE INDEX "ix__dav_props:resource" ON _dav_props (resource);
CREATE INDEX "ix__dav_props:user,name,value" ON _dav_props (user, name, value);
CREATE TABLE _dav_inbox (id TEXT PRIMARY KEY, user TEXT NOT NULL, uid TEXT NOT NULL, method TEXT NOT NULL, sequence INTEGER NOT NULL, organizer TEXT NOT NULL, body TEXT NOT NULL, created_at INTEGER NOT NULL) STRICT;
CREATE INDEX "ix__dav_inbox:user" ON _dav_inbox (user, created_at);
CREATE TABLE _dav_walks (id TEXT PRIMARY KEY, user TEXT NOT NULL, entry TEXT NOT NULL, root TEXT NOT NULL, mark INTEGER, staged INTEGER, failed INTEGER NOT NULL DEFAULT 0, created_at INTEGER NOT NULL) STRICT;
CREATE TABLE _dav_walk_folders (walk TEXT NOT NULL, folder TEXT NOT NULL, depth INTEGER NOT NULL, after TEXT, PRIMARY KEY (walk, folder)) STRICT, WITHOUT ROWID;
CREATE INDEX "ix__dav_walk_folders:walk,depth" ON _dav_walk_folders (walk, depth);
CREATE TABLE _dav_copies (id TEXT PRIMARY KEY, user TEXT NOT NULL, entry TEXT NOT NULL, root TEXT NOT NULL, mark INTEGER, phase TEXT NOT NULL, created_at INTEGER NOT NULL) STRICT;
CREATE TABLE _dav_sync_names (user TEXT NOT NULL, entry TEXT NOT NULL, scope TEXT NOT NULL, id TEXT NOT NULL, name TEXT NOT NULL, folder INTEGER NOT NULL, at INTEGER NOT NULL, PRIMARY KEY (user, entry, scope, id)) STRICT, WITHOUT ROWID;
CREATE INDEX "ix__dav_sync_names:entry,scope,id" ON _dav_sync_names (entry, scope, id);
-- down
-- This step loses the data of: _dav_copies, _dav_inbox, _dav_props, _dav_sync_names, _dav_walk_folders, _dav_walks
DROP TABLE _dav_sync_names;
DROP TABLE _dav_copies;
DROP TABLE _dav_walk_folders;
DROP TABLE _dav_walks;
DROP TABLE _dav_inbox;
DROP TABLE _dav_props;
