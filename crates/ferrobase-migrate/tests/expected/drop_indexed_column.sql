-- ferrobase migration, format 1
-- up
-- This step loses the data of: notes_notes.title
CREATE TABLE "_new_notes_notes" (
    "id" TEXT PRIMARY KEY NOT NULL,
    "n" INTEGER CONSTRAINT "ck_notes_notes_n" CHECK ("n" BETWEEN -9007199254740991 AND 9007199254740991),
    "_version" INTEGER NOT NULL DEFAULT 1,
    "_seq" INTEGER NOT NULL DEFAULT 0
) STRICT;
INSERT INTO "_new_notes_notes" ("id", "n", "_version", "_seq")
SELECT "id", "n", "_version", "_seq" FROM "notes_notes";
DROP TABLE "notes_notes";
ALTER TABLE "_new_notes_notes" RENAME TO "notes_notes";
CREATE INDEX "ix_notes_notes:_seq" ON "notes_notes" ("_seq");
-- down
ALTER TABLE "notes_notes" ADD COLUMN "title" TEXT;
CREATE INDEX "ix_notes_notes:title" ON "notes_notes" ("title");
