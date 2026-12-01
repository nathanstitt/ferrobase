-- ferrobase migration, format 1
-- up
-- This step loses the data of: notes_notes.title
CREATE TABLE "_new_notes_notes" (
    "id" TEXT PRIMARY KEY NOT NULL,
    "title" TEXT NOT NULL,
    "_version" INTEGER NOT NULL DEFAULT 1
) STRICT;
INSERT INTO "_new_notes_notes" ("id", "title", "_version")
SELECT "id", COALESCE("title", 'untitled'), "_version" FROM "notes_notes";
DROP TABLE "notes_notes";
ALTER TABLE "_new_notes_notes" RENAME TO "notes_notes";
-- down
CREATE TABLE "_new_notes_notes" (
    "id" TEXT PRIMARY KEY NOT NULL,
    "title" TEXT,
    "_version" INTEGER NOT NULL DEFAULT 1
) STRICT;
INSERT INTO "_new_notes_notes" ("id", "title", "_version")
SELECT "id", "title", "_version" FROM "notes_notes";
DROP TABLE "notes_notes";
ALTER TABLE "_new_notes_notes" RENAME TO "notes_notes";
