-- ferrobase migration, format 1
-- up
CREATE TABLE "notes_notes" (
    "id" TEXT PRIMARY KEY NOT NULL,
    "title" TEXT,
    "_version" INTEGER NOT NULL DEFAULT 1,
    "_seq" INTEGER NOT NULL DEFAULT 0
) STRICT;
CREATE INDEX "ix_notes_notes:_seq" ON "notes_notes" ("_seq");
-- down
-- This step loses the data of: notes_notes
DROP TABLE "notes_notes";
