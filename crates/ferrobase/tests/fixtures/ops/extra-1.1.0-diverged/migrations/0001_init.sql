-- ferrobase migration, format 1
-- up
CREATE TABLE "extra_items" (
    "id" TEXT PRIMARY KEY NOT NULL,
    "attachment" TEXT CONSTRAINT "ck_extra_items_attachment" CHECK (length("attachment") = 26),
    "title" TEXT NOT NULL,
    "_version" INTEGER NOT NULL DEFAULT 1,
    "_seq" INTEGER NOT NULL DEFAULT 0
) STRICT;
CREATE INDEX "ix_extra_items:_seq" ON "extra_items" ("_seq");
-- down
-- This step loses the data of: extra_items
-- This step frees the files of: extra/items.attachment
DROP TABLE "extra_items";
