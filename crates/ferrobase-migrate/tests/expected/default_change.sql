-- ferrobase migration, format 1
-- up
CREATE TABLE "_new_notes_notes" (
    "id" TEXT PRIMARY KEY NOT NULL,
    "count" INTEGER NOT NULL DEFAULT 5,
    "_version" INTEGER NOT NULL DEFAULT 1
) STRICT;
INSERT INTO "_new_notes_notes" ("id", "count", "_version")
SELECT "id", "count", "_version" FROM "notes_notes";
DROP TABLE "notes_notes";
ALTER TABLE "_new_notes_notes" RENAME TO "notes_notes";
-- down
CREATE TABLE "_new_notes_notes" (
    "id" TEXT PRIMARY KEY NOT NULL,
    "count" INTEGER NOT NULL DEFAULT 0,
    "_version" INTEGER NOT NULL DEFAULT 1
) STRICT;
INSERT INTO "_new_notes_notes" ("id", "count", "_version")
SELECT "id", "count", "_version" FROM "notes_notes";
DROP TABLE "notes_notes";
ALTER TABLE "_new_notes_notes" RENAME TO "notes_notes";
