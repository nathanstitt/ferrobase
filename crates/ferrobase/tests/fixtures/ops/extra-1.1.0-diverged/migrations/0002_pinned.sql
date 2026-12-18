-- ferrobase migration, format 1
-- up
-- This file differs from 0002 of extra-1.1.0: a downgrade to it from the ledger of 1.1.0 is diverged.
ALTER TABLE "extra_items" ADD COLUMN "pinned" INTEGER CONSTRAINT "ck_extra_items_pinned" CHECK ("pinned" IN (0, 1));
-- down
-- This step loses the data of: extra_items.pinned
CREATE TABLE "_new_extra_items" (
    "id" TEXT PRIMARY KEY NOT NULL,
    "attachment" TEXT CONSTRAINT "ck_extra_items_attachment" CHECK (length("attachment") = 26),
    "title" TEXT NOT NULL,
    "_version" INTEGER NOT NULL DEFAULT 1,
    "_seq" INTEGER NOT NULL DEFAULT 0
) STRICT;
INSERT INTO "_new_extra_items" ("id", "attachment", "title", "_version", "_seq")
SELECT "id", "attachment", "title", "_version", "_seq" FROM "extra_items";
DROP TABLE "extra_items";
ALTER TABLE "_new_extra_items" RENAME TO "extra_items";
CREATE INDEX "ix_extra_items:_seq" ON "extra_items" ("_seq");
