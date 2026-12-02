-- ferrobase migration, format 1
-- up
CREATE TABLE "_new_notes_notes" (
    "id" TEXT PRIMARY KEY NOT NULL,
    "mood" TEXT CONSTRAINT "ck_notes_notes_mood" CHECK ("mood" IN ('a', 'b', 'c')),
    "_version" INTEGER NOT NULL DEFAULT 1,
    "_seq" INTEGER NOT NULL DEFAULT 0
) STRICT;
INSERT INTO "_new_notes_notes" ("id", "mood", "_version", "_seq")
SELECT "id", "mood", "_version", "_seq" FROM "notes_notes";
DROP TABLE "notes_notes";
ALTER TABLE "_new_notes_notes" RENAME TO "notes_notes";
CREATE INDEX "ix_notes_notes:_seq" ON "notes_notes" ("_seq");
-- This migration has no down section: the down would remove values of the enum notes.mood, and the field has no default to put in the rows that hold them
