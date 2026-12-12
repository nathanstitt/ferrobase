-- ferrobase migration, format 1
-- up
CREATE TABLE "notes_notes" (
    "id" TEXT PRIMARY KEY NOT NULL,
    "owner" TEXT NOT NULL REFERENCES "users"("id") ON DELETE CASCADE,
    "private" INTEGER NOT NULL CONSTRAINT "ck_notes_notes_private" CHECK ("private" IN (0, 1)),
    "title" TEXT NOT NULL,
    "_version" INTEGER NOT NULL DEFAULT 1
) STRICT;
-- down
-- This step loses the data of: notes_notes
DROP TABLE "notes_notes";
