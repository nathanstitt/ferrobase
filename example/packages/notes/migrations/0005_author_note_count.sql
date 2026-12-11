-- ferrobase migration, format 1
-- up
ALTER TABLE "notes_authors" ADD COLUMN "note_count" INTEGER NOT NULL DEFAULT 0 CONSTRAINT "ck_notes_authors_note_count" CHECK ("note_count" BETWEEN -9007199254740991 AND 9007199254740991);
-- down
-- This step loses the data of: notes_authors.note_count
CREATE TABLE "_new_notes_authors" (
    "id" TEXT PRIMARY KEY NOT NULL,
    "name" TEXT NOT NULL,
    "user" TEXT NOT NULL REFERENCES "users"("id") ON DELETE CASCADE,
    "_version" INTEGER NOT NULL DEFAULT 1,
    "_seq" INTEGER NOT NULL DEFAULT 0
) STRICT;
INSERT INTO "_new_notes_authors" ("id", "name", "user", "_version", "_seq")
SELECT "id", "name", "user", "_version", "_seq" FROM "notes_authors";
DROP TABLE "notes_authors";
ALTER TABLE "_new_notes_authors" RENAME TO "notes_authors";
CREATE INDEX "ix_notes_authors:_seq" ON "notes_authors" ("_seq");
CREATE UNIQUE INDEX "ix_notes_authors:user" ON "notes_authors" ("user");
