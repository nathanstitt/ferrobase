-- ferrobase migration, format 1
-- up
CREATE TABLE "fbtest_shared" (
    "id" TEXT PRIMARY KEY NOT NULL,
    "group_id" TEXT NOT NULL REFERENCES "user_groups"("id") ON DELETE CASCADE,
    "title" TEXT,
    "_version" INTEGER NOT NULL DEFAULT 1,
    "_seq" INTEGER NOT NULL DEFAULT 0
) STRICT;
CREATE INDEX "ix_fbtest_shared:_seq" ON "fbtest_shared" ("_seq");
-- down
-- This step loses the data of: fbtest_shared
DROP TABLE "fbtest_shared";
