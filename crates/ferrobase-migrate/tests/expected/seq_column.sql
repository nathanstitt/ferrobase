-- ferrobase migration, format 1
-- up
ALTER TABLE "notes_notes" ADD COLUMN "_seq" INTEGER NOT NULL DEFAULT 0;
CREATE INDEX "ix_notes_notes:_seq" ON "notes_notes" ("_seq");
-- down
-- This step loses the data of: notes_notes._seq
CREATE TABLE "_new_notes_notes" (
    "id" TEXT PRIMARY KEY NOT NULL,
    "title" TEXT NOT NULL,
    "_version" INTEGER NOT NULL DEFAULT 1
) STRICT;
INSERT INTO "_new_notes_notes" ("id", "title", "_version")
SELECT "id", "title", "_version" FROM "notes_notes";
DROP TABLE "notes_notes";
ALTER TABLE "_new_notes_notes" RENAME TO "notes_notes";
