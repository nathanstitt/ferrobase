-- ferrobase migration, format 1
-- up
CREATE TABLE _dav_props (user TEXT NOT NULL, resource TEXT NOT NULL, name TEXT NOT NULL, value TEXT NOT NULL, updated_at INTEGER NOT NULL, PRIMARY KEY (user, resource, name)) STRICT, WITHOUT ROWID;
CREATE INDEX "ix__dav_props:resource" ON _dav_props (resource);
CREATE INDEX "ix__dav_props:user,name,value" ON _dav_props (user, name, value);
CREATE TABLE _dav_inbox (id TEXT PRIMARY KEY, user TEXT NOT NULL, uid TEXT NOT NULL, method TEXT NOT NULL, sequence INTEGER NOT NULL, organizer TEXT NOT NULL, body TEXT NOT NULL, created_at INTEGER NOT NULL) STRICT;
CREATE INDEX "ix__dav_inbox:user" ON _dav_inbox (user, created_at);
-- down
-- This step loses the data of: _dav_inbox, _dav_props
DROP TABLE _dav_inbox;
DROP TABLE _dav_props;
