-- ferrobase migration, format 1
-- up
CREATE TABLE "group_members" (
    "id" TEXT PRIMARY KEY NOT NULL,
    "group_id" TEXT NOT NULL REFERENCES "user_groups"("id") ON DELETE CASCADE,
    "user" TEXT NOT NULL REFERENCES "users"("id") ON DELETE CASCADE,
    "_version" INTEGER NOT NULL DEFAULT 1,
    "_seq" INTEGER NOT NULL DEFAULT 0
) STRICT;
CREATE UNIQUE INDEX "ix_group_members:group_id,user" ON "group_members" ("group_id", "user");
CREATE INDEX "ix_group_members:user" ON "group_members" ("user");
CREATE INDEX "ix_group_members:_seq" ON "group_members" ("_seq");
CREATE TABLE "user_groups" (
    "id" TEXT PRIMARY KEY NOT NULL,
    "description" TEXT,
    "name" TEXT NOT NULL,
    "_version" INTEGER NOT NULL DEFAULT 1,
    "_seq" INTEGER NOT NULL DEFAULT 0
) STRICT;
CREATE UNIQUE INDEX "ix_user_groups:name" ON "user_groups" ("name");
CREATE INDEX "ix_user_groups:_seq" ON "user_groups" ("_seq");
-- down
-- This step loses the data of: group_members, user_groups
DROP TABLE "group_members";
DROP TABLE "user_groups";
