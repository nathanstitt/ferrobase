-- ferrobase migration, format 1
-- up
CREATE TABLE "notes_authors" (
    "id" TEXT PRIMARY KEY NOT NULL,
    "name" TEXT NOT NULL,
    "user" TEXT NOT NULL REFERENCES "users"("id") ON DELETE CASCADE,
    "_version" INTEGER NOT NULL DEFAULT 1,
    "_seq" INTEGER NOT NULL DEFAULT 0
) STRICT;
CREATE UNIQUE INDEX "ix_notes_authors:user" ON "notes_authors" ("user");
CREATE INDEX "ix_notes_authors:_seq" ON "notes_authors" ("_seq");
ALTER TABLE "notes_notes" ADD COLUMN "author" TEXT REFERENCES "notes_authors"("id") ON DELETE SET NULL;
-- down
-- This step loses the data of: notes_authors, notes_notes.author
CREATE TABLE "_new_notes_notes" (
    "id" TEXT PRIMARY KEY NOT NULL,
    "owner" TEXT NOT NULL REFERENCES "users"("id") ON DELETE CASCADE,
    "private" INTEGER NOT NULL CONSTRAINT "ck_notes_notes_private" CHECK ("private" IN (0, 1)),
    "title" TEXT NOT NULL,
    "_version" INTEGER NOT NULL DEFAULT 1,
    "_seq" INTEGER NOT NULL DEFAULT 0
) STRICT;
INSERT INTO "_new_notes_notes" ("id", "owner", "private", "title", "_version", "_seq")
SELECT "id", "owner", "private", "title", "_version", "_seq" FROM "notes_notes";
DROP TABLE "notes_notes";
ALTER TABLE "_new_notes_notes" RENAME TO "notes_notes";
CREATE INDEX "ix_notes_notes:_seq" ON "notes_notes" ("_seq");
DROP TABLE "notes_authors";
