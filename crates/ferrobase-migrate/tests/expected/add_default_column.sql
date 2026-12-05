-- ferrobase migration, format 1
-- up
ALTER TABLE "notes_notes" ADD COLUMN "pinned" INTEGER NOT NULL DEFAULT 0 CONSTRAINT "ck_notes_notes_pinned" CHECK ("pinned" IN (0, 1));
-- down
-- This step loses the data of: notes_notes.pinned
CREATE TABLE "_new_notes_notes" (
    "id" TEXT PRIMARY KEY NOT NULL,
    "title" TEXT NOT NULL,
    "_version" INTEGER NOT NULL DEFAULT 1,
    "_seq" INTEGER NOT NULL DEFAULT 0
) STRICT;
INSERT INTO "_new_notes_notes" ("id", "title", "_version", "_seq")
SELECT "id", "title", "_version", "_seq" FROM "notes_notes";
DROP TABLE "notes_notes";
ALTER TABLE "_new_notes_notes" RENAME TO "notes_notes";
CREATE INDEX "ix_notes_notes:_seq" ON "notes_notes" ("_seq");
