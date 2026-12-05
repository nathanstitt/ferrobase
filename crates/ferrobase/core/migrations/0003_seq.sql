-- ferrobase migration, format 1
-- up
ALTER TABLE "users" ADD COLUMN "_seq" INTEGER NOT NULL DEFAULT 0;
CREATE INDEX "ix_users:_seq" ON "users" ("_seq");
-- down
-- This step loses the data of: users._seq
CREATE TABLE "_new_users" (
    "id" TEXT PRIMARY KEY NOT NULL,
    "_version" INTEGER NOT NULL DEFAULT 1,
    "role" TEXT NOT NULL DEFAULT 'member'
) STRICT;
INSERT INTO "_new_users" ("id", "_version", "role")
SELECT "id", "_version", "role" FROM "users";
DROP TABLE "users";
ALTER TABLE "_new_users" RENAME TO "users";
