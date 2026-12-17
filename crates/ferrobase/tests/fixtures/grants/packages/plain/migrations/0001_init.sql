-- ferrobase migration, format 1
-- up
CREATE TABLE "plain_items" (
    "id" TEXT PRIMARY KEY NOT NULL,
    "title" TEXT NOT NULL,
    "_version" INTEGER NOT NULL DEFAULT 1,
    "_seq" INTEGER NOT NULL DEFAULT 0
) STRICT;
CREATE INDEX "ix_plain_items:_seq" ON "plain_items" ("_seq");
-- down
-- This step loses the data of: plain_items
DROP TABLE "plain_items";
