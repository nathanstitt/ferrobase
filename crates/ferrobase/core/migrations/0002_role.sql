-- ferrobase migration, format 1
-- up
ALTER TABLE "users" ADD COLUMN "role" TEXT NOT NULL DEFAULT 'member';
-- down
-- This step loses the data of: users.role
CREATE TABLE "_new_users" (
    "id" TEXT PRIMARY KEY NOT NULL,
    "_version" INTEGER NOT NULL DEFAULT 1
) STRICT;
INSERT INTO "_new_users" ("id", "_version")
SELECT "id", "_version" FROM "users";
DROP TABLE "users";
ALTER TABLE "_new_users" RENAME TO "users";
