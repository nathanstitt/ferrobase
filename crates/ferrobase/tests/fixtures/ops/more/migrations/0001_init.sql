-- ferrobase migration, format 1
-- up
CREATE TABLE "more_items" (
    "id" TEXT PRIMARY KEY NOT NULL,
    "name" TEXT NOT NULL,
    "_version" INTEGER NOT NULL DEFAULT 1,
    "_seq" INTEGER NOT NULL DEFAULT 0
) STRICT;
CREATE INDEX "ix_more_items:_seq" ON "more_items" ("_seq");
-- down
-- This step loses the data of: more_items
DROP TABLE "more_items";
