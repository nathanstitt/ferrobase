-- ferrobase migration, format 1
-- up
CREATE TABLE "fbtest_items" (
    "id" TEXT PRIMARY KEY NOT NULL,
    "title" TEXT,
    "_version" INTEGER NOT NULL DEFAULT 1,
    "_seq" INTEGER NOT NULL DEFAULT 0
) STRICT;
CREATE INDEX "ix_fbtest_items:_seq" ON "fbtest_items" ("_seq");
-- down
-- This step loses the data of: fbtest_items
DROP TABLE "fbtest_items";
